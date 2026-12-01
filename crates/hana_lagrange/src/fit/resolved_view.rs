//! Resolve target geometry once before an application checks its framing constraints.

use bevy::ecs::system::SystemParam;
use bevy::prelude::Assets;
use bevy::prelude::Camera;
use bevy::prelude::Children;
use bevy::prelude::Entity;
use bevy::prelude::GlobalTransform;
use bevy::prelude::Has;
use bevy::prelude::Mesh;
use bevy::prelude::Projection;
use bevy::prelude::Query;
use bevy::prelude::Reflect;
use bevy::prelude::Res;
use bevy::prelude::Vec2;
use bevy::prelude::Vec3;
use hana_kana::Position;

use super::FitBoundsSource;
use super::geometry::FitAnchor;
use super::geometry::FitMeshQuery;
use super::geometry::FitSolution;
use super::geometry::FitViewportInsets;
use super::triggers;
use super::triggers::FitRequest;
use super::triggers::HigherCameraRequestController;
use crate::CameraRequestPreparationError;
use crate::OrbitAngles;
use crate::OrbitCam;

/// A fitted view that an application has resolved before submitting its animation.
/// Fit requests retain their target, duration, easing and lifecycle when using this view.
#[derive(Clone, Copy, Debug, Reflect)]
pub struct ResolvedFitView {
    focus:  Vec3,
    radius: f32,
}

impl ResolvedFitView {
    /// Returns a view with a finite focus and a finite radius above zero, or `None`.
    #[must_use]
    pub fn new(focus: Vec3, radius: f32) -> Option<Self> {
        (focus.is_finite() && radius.is_finite() && radius > 0.0).then_some(Self { focus, radius })
    }

    /// The world-space focus of the fitted silhouette.
    #[must_use]
    pub const fn focus(self) -> Vec3 { self.focus }

    /// The fitted orbital radius.
    #[must_use]
    pub const fn radius(self) -> f32 { self.radius }
}

/// Resolves fitted views from target geometry without moving the camera.
#[derive(SystemParam)]
pub struct FitViews<'w, 's> {
    cameras:    Query<'w, 's, (&'static Camera, &'static Projection, Has<OrbitCam>)>,
    geometry:   FitMeshQuery<'w, 's>,
    children:   Query<'w, 's, &'static Children>,
    transforms: Query<'w, 's, &'static GlobalTransform>,
    meshes:     Res<'w, Assets<Mesh>>,
}

impl FitViews<'_, '_> {
    /// Run the same geometry extraction and centred solve as `ZoomToFit`, without moving
    /// the camera. The application can then check neighbours before publishing the view.
    ///
    /// # Errors
    ///
    /// Returns a preparation error if the camera or target geometry is unavailable,
    /// the viewport or projection cannot support the fit, or the target cannot be
    /// placed beyond the active near plane.
    pub fn resolve(
        &self,
        camera: Entity,
        target: Entity,
        orbit: OrbitAngles,
        margin: f32,
    ) -> Result<ResolvedFitView, CameraRequestPreparationError> {
        let (camera, projection, orbit_camera) = self
            .cameras
            .get(camera)
            .map_err(|_| CameraRequestPreparationError::MissingCamera)?;
        let fit = triggers::prepare_fit_for_target(
            &FitRequest {
                controller: if orbit_camera {
                    HigherCameraRequestController::Orbit
                } else {
                    HigherCameraRequestController::FreeFlight
                },
                context: "ResolvedFitView",
                bounds: &FitBoundsSource::MeasureTarget,
                target,
                yaw: orbit.yaw,
                pitch: orbit.pitch,
                margin,
                anchor: FitAnchor::Center,
                offset_px: Vec2::ZERO,
                viewport_insets: FitViewportInsets::NONE,
                projection,
                camera,
            },
            &self.geometry,
            &self.children,
            &self.transforms,
            &self.meshes,
        )?;
        ResolvedFitView::new(*fit.focus, fit.radius)
            .ok_or(CameraRequestPreparationError::MissingTargetGeometry)
    }
}

/// Whether a request still needs geometry fitting or carries an application-checked view.
#[derive(Clone, Copy, Default, Reflect)]
pub(super) enum FitViewSource {
    #[default]
    TargetGeometry,
    Resolved(ResolvedFitView),
}

impl FitViewSource {
    pub(super) fn resolve(
        self,
        fit: impl FnOnce() -> Result<FitSolution, CameraRequestPreparationError>,
    ) -> Result<FitSolution, CameraRequestPreparationError> {
        match self {
            Self::TargetGeometry => fit(),
            Self::Resolved(view) => Ok(FitSolution {
                focus:  Position(view.focus),
                radius: view.radius,
            }),
        }
    }
}
