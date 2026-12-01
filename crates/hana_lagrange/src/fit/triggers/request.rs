use bevy::prelude::Assets;
use bevy::prelude::Camera;
use bevy::prelude::Children;
use bevy::prelude::Commands;
use bevy::prelude::Entity;
use bevy::prelude::GlobalTransform;
use bevy::prelude::Mesh;
use bevy::prelude::Projection;
use bevy::prelude::Query;
use bevy::prelude::Vec2;
use bevy::prelude::Vec3;
use bevy::prelude::warn;

use crate::animation;
use crate::animation::AnimationRejected;
use crate::animation::AnimationRejectionReason;
use crate::animation::AnimationSource;
use crate::animation::CameraMoveError;
use crate::animation::CameraRequestPreparationError;
use crate::animation::PlayAnimation;
use crate::fit::FitBoundsSource;
use crate::fit::geometry;
use crate::fit::geometry::FitAnchor;
use crate::fit::geometry::FitError;
use crate::fit::geometry::FitMeshQuery;
use crate::fit::geometry::FitNearPlane;
use crate::fit::geometry::FitSolution;
use crate::fit::geometry::FitViewportInsets;

/// The camera family a facade request prepares through.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::fit) enum HigherCameraRequestController {
    Orbit,
    FreeFlight,
}

/// Whether one component preparation needs is present on the camera entity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CameraRequestPart {
    Available,
    Missing,
}

impl<T, E> From<Result<T, E>> for CameraRequestPart {
    fn from(result: Result<T, E>) -> Self { result.map_or(Self::Missing, |_| Self::Available) }
}

/// The outcome of one facade preparation.
pub(super) enum HigherCameraRequestPreparation {
    /// Preparation produced the raw facade request consumed by retained admission.
    Prepared(PlayAnimation),
    /// Preparation rejected the request before retained state could be mutated.
    Rejected(AnimationRejectionReason),
}

impl From<Result<PlayAnimation, AnimationRejectionReason>> for HigherCameraRequestPreparation {
    fn from(result: Result<PlayAnimation, AnimationRejectionReason>) -> Self {
        match result {
            Ok(request) => Self::Prepared(request),
            Err(reason) => Self::Rejected(reason),
        }
    }
}

/// Selects exactly one camera family before controller-specific preparation.
pub(super) const fn higher_camera_request_controller(
    orbit_controller: CameraRequestPart,
    free_flight_controller: CameraRequestPart,
    camera_basis: CameraRequestPart,
) -> Result<HigherCameraRequestController, AnimationRejectionReason> {
    match (orbit_controller, free_flight_controller, camera_basis) {
        (CameraRequestPart::Available, CameraRequestPart::Missing, _) => {
            Ok(HigherCameraRequestController::Orbit)
        },
        (
            CameraRequestPart::Missing,
            CameraRequestPart::Available,
            CameraRequestPart::Available,
        ) => Ok(HigherCameraRequestController::FreeFlight),
        (CameraRequestPart::Missing, CameraRequestPart::Available, CameraRequestPart::Missing) => {
            Err(AnimationRejectionReason::MissingCameraBasis)
        },
        (CameraRequestPart::Missing, CameraRequestPart::Missing, _) => {
            Err(AnimationRejectionReason::NoCameraController)
        },
        (CameraRequestPart::Available, CameraRequestPart::Available, _) => {
            Err(AnimationRejectionReason::ConflictingCameraControllers)
        },
    }
}

pub(super) const fn request_preparation_rejection(
    error: CameraRequestPreparationError,
) -> AnimationRejectionReason {
    AnimationRejectionReason::RequestPreparationFailed(error)
}

pub(super) fn invalid_move_rejection(error: CameraMoveError) -> AnimationRejectionReason {
    animation::warn_rejected_camera_move(&error);
    AnimationRejectionReason::InvalidMove(error)
}

/// Commits exactly one outcome for one higher-level facade event.
pub(super) fn finish_higher_camera_request_preparation(
    commands: &mut Commands,
    camera: Entity,
    source: AnimationSource,
    target: Entity,
    preparation: HigherCameraRequestPreparation,
) {
    match preparation {
        HigherCameraRequestPreparation::Prepared(request) => commands.trigger(request),
        HigherCameraRequestPreparation::Rejected(reason) => {
            commands.trigger(AnimationRejected {
                camera,
                source,
                target: Some(target),
                reason,
            });
        },
    }
}

/// Parameters for a fit calculation request.
pub(in crate::fit) struct FitRequest<'a> {
    pub(in crate::fit) controller:      HigherCameraRequestController,
    pub(in crate::fit) context:         &'a str,
    pub(in crate::fit) bounds:          &'a FitBoundsSource,
    pub(in crate::fit) target:          Entity,
    pub(in crate::fit) yaw:             f32,
    pub(in crate::fit) pitch:           f32,
    pub(in crate::fit) margin:          f32,
    pub(in crate::fit) anchor:          FitAnchor,
    pub(in crate::fit) offset_px:       Vec2,
    pub(in crate::fit) viewport_insets: FitViewportInsets,
    pub(in crate::fit) projection:      &'a Projection,
    pub(in crate::fit) camera:          &'a Camera,
}

/// Shared fit preparation used by fit-family facade observers.
/// Measures the hierarchy or reads request-owned world bounds, then solves for
/// the requested camera orientation.
pub(in crate::fit) fn prepare_fit_for_target(
    request: &FitRequest,
    mesh_query: &FitMeshQuery,
    children_query: &Query<&Children>,
    global_transform_query: &Query<&GlobalTransform>,
    meshes: &Assets<Mesh>,
) -> Result<FitSolution, CameraRequestPreparationError> {
    let context = request.context;
    let target = request.target;
    let (vertices, geometric_center) = match request.bounds {
        FitBoundsSource::MeasureTarget => {
            global_transform_query.get(target).map_err(|_| {
                warn!("{context}: target {target:?} has no GlobalTransform");
                CameraRequestPreparationError::MissingTargetTransform
            })?;
            geometry::extract_mesh_vertices(
                target,
                children_query,
                mesh_query,
                global_transform_query,
                meshes,
            )
            .ok_or_else(|| {
                warn!("{context}: Failed to extract mesh vertices for entity {target:?}");
                CameraRequestPreparationError::MissingTargetGeometry
            })?
        },
        FitBoundsSource::WorldBounds(points) => {
            if points.is_empty() || points.iter().any(|point| !point.is_finite()) {
                return Err(CameraRequestPreparationError::MissingTargetGeometry);
            }
            let (minimum, maximum) = points.iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(minimum, maximum), point| (minimum.min(*point), maximum.max(*point)),
            );
            (points.clone(), minimum * 0.5 + maximum * 0.5)
        },
    };

    geometry::calculate_fit(
        &vertices,
        geometric_center,
        request.yaw,
        request.pitch,
        request.margin,
        request.anchor,
        request.offset_px,
        request.viewport_insets,
        request.projection,
        match request.controller {
            HigherCameraRequestController::Orbit => FitNearPlane::OrbitRadius,
            HigherCameraRequestController::FreeFlight => FitNearPlane::Fixed,
        },
        request.camera,
    )
    .map_err(|error| {
        warn!("{context}: Failed to calculate fit for entity {target:?}: {error}");
        match error {
            FitError::NoViewport => CameraRequestPreparationError::ViewportUnavailable,
            FitError::PointsBehindCamera => CameraRequestPreparationError::PointsBehindCamera,
            FitError::UnsupportedProjection => CameraRequestPreparationError::UnsupportedProjection,
        }
    })
}
