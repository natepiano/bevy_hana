//! Restore the natural width of a visible world tooltip after a camera change.

use bevy::camera::NormalizedRenderTarget;
use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::placement_state::SideRoomWidth;
use super::placement_state::TooltipPlacementDecision;
use super::placement_state::TooltipPlacementState;
use super::placement_state::WorldTooltipView;
use super::viewport::TooltipSide;
use super::world;
use super::world_target::TooltipCameraView;
use crate::panel::DiegeticPanel;
use crate::panel::PanelAttachment;
use crate::panel::PanelAttachmentAuthored;
use crate::widgets::tooltip::MaterializedTooltip;
use crate::widgets::tooltip::TooltipFor;
use crate::widgets::tooltip::TooltipPresentationCamera;
use crate::widgets::tooltip::TooltipWidthConstraint;
use crate::widgets::tooltip::TooltipWidthConstraintRequest;
use crate::widgets::tooltip::declaration::TooltipPhase;
use crate::widgets::tooltip::materialization::WorldTooltipRasterFitAwaitingPlacement;
use crate::widgets::tooltip::resize::WorldTooltipResizeFitPending;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorldFitPurpose {
    Initial,
    Resize,
    Raster,
    WidthTrial,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WidthTrialTarget {
    Window(Entity),
    Image,
}

/// `WidthTrialView` records the viewport before `world_placement_area` applies panel insets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WidthTrialView {
    camera:      WorldTooltipView,
    order:       isize,
    target:      WidthTrialTarget,
    window_size: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WorldWidthRestore {
    Inactive,
    Constrained(Vec2),
    AwaitingSide(Vec2, WidthTrialView),
    Watching(Vec2, WidthTrialView, TooltipSide),
    Trial(Vec2, WidthTrialView, TooltipSide),
    Ready(PanelAttachment),
}

impl WorldWidthRestore {
    pub(super) const fn is_trial(&self) -> bool { matches!(self, Self::Trial(..)) }
}

impl TooltipPlacementState {
    pub(in crate::widgets::tooltip) const fn cancel_world_width_restore(&mut self) {
        self.world_width_restore = WorldWidthRestore::Inactive;
    }

    pub(super) fn record_accepted_side(placement: &mut Mut<'_, Self>, side: TooltipSide) {
        if let WorldWidthRestore::AwaitingSide(natural_size, view) = placement.world_width_restore {
            placement.bypass_change_detection().world_width_restore =
                WorldWidthRestore::Watching(natural_size, view, side);
        }
    }

    pub(super) fn allows_world_side(&self, side: TooltipSide) -> bool {
        !matches!(self.world_width_restore, WorldWidthRestore::Trial(_, _, accepted) if side != accepted)
    }

    pub(super) fn finish_width_trial(
        placement: &mut Mut<'_, Self>,
        decision: TooltipPlacementDecision,
    ) {
        let WorldWidthRestore::Trial(natural_size, view, side) = placement.world_width_restore
        else {
            return;
        };
        let next = match decision {
            TooltipPlacementDecision::Fits => WorldWidthRestore::Ready(placement.attachment),
            TooltipPlacementDecision::Move(attachment) => WorldWidthRestore::Ready(attachment),
            _ => WorldWidthRestore::Watching(natural_size, view, side),
        };
        // Only the applied attachment affects TooltipReadinessInputChanges.
        placement.bypass_change_detection().world_width_restore = next;
    }

    pub(in crate::widgets::tooltip) const fn natural_width_ready(&self) -> bool {
        matches!(self.world_width_restore, WorldWidthRestore::Ready(_))
    }

    pub(in crate::widgets::tooltip) fn apply_width_attachment(
        &mut self,
        entity: Entity,
        materialized: &MaterializedTooltip,
        commands: &mut Commands<'_, '_>,
    ) {
        if let WorldWidthRestore::Ready(attachment) = self.world_width_restore {
            self.attachment = attachment;
            self.side_room_width = SideRoomWidth::Unused;
            commands.entity(entity).insert((
                PanelAttachmentAuthored::new(
                    materialized.target,
                    attachment.source_anchor(),
                    attachment.target_anchor(),
                ),
                attachment.offset(),
            ));
        }
        self.cancel_world_width_restore();
    }
}

pub(super) fn measure_natural_panel(panel: &DiegeticPanel, size: Vec2) -> DiegeticPanel {
    let mut natural = panel.clone();
    natural.set_width(size.x);
    natural.set_height(size.y);
    natural
}

#[derive(SystemParam)]
pub(in crate::widgets::tooltip) struct WorldPlacementCamera<'w, 's> {
    cameras: Query<
        'w,
        's,
        (
            Ref<'static, Camera>,
            Ref<'static, GlobalTransform>,
            Option<Ref<'static, RenderTarget>>,
            Option<Ref<'static, RenderLayers>>,
        ),
    >,
    windows:                   Query<'w, 's, Ref<'static, Window>>,
    transforms: Query<'w, 's, (Ref<'static, Transform>, Option<Ref<'static, ChildOf>>)>,
    pub(super) primary_window: Query<'w, 's, Entity, With<PrimaryWindow>>,
}

impl WorldPlacementCamera<'_, '_> {
    pub(super) fn render_layers(&self, input: Option<&TooltipPresentationCamera>) -> RenderLayers {
        input
            .and_then(|input| self.cameras.get(input.camera).ok())
            .and_then(|(_, _, _, layers)| layers.map(|layers| layers.into_inner().clone()))
            .unwrap_or_else(|| RenderLayers::layer(0))
    }

    fn camera_input_changed(
        &self,
        input: &Ref<'_, TooltipPresentationCamera>,
        previous_target: WidthTrialTarget,
    ) -> bool {
        let Ok((camera, global, target, _)) = self.cameras.get(input.camera) else {
            return false;
        };
        let window_changed = || {
            let Some(NormalizedRenderTarget::Window(window)) = target
                .as_ref()
                .and_then(|target| target.normalize(self.primary_window.single().ok()))
            else {
                return false;
            };
            previous_target != WidthTrialTarget::Window(window.entity())
                || self
                    .windows
                    .get(window.entity())
                    .is_ok_and(|window| window.is_changed())
        };
        input.is_changed()
            || camera.is_changed()
            || global.is_changed()
            || target.as_ref().is_some_and(DetectChanges::is_changed)
            || window_changed()
            || camera_pose_changed(input.camera, &self.transforms)
    }

    pub(super) fn record_world_camera(
        &self,
        placement: &mut Mut<'_, TooltipPlacementState>,
        view: &TooltipCameraView<'_>,
        window_size: Vec2,
    ) {
        let (WorldWidthRestore::Constrained(natural_size)
        | WorldWidthRestore::AwaitingSide(natural_size, _)
        | WorldWidthRestore::Watching(natural_size, ..)) = placement.world_width_restore
        else {
            return;
        };
        let current = self.width_trial_view(view, view.global_transform, window_size);
        let next = WorldWidthRestore::AwaitingSide(natural_size, current);
        if placement.world_width_restore != next {
            placement.bypass_change_detection().world_width_restore = next;
        }
    }

    fn width_trial_view(
        &self,
        view: &TooltipCameraView<'_>,
        transform: &GlobalTransform,
        window_size: Vec2,
    ) -> WidthTrialView {
        WidthTrialView {
            camera:      WorldTooltipView {
                clip_from_view:  view.camera.clip_from_view(),
                world_from_view: transform.to_matrix(),
                viewport:        view.viewport,
            },
            order:       view.camera.order,
            target:      view
                .window
                .map_or(WidthTrialTarget::Image, WidthTrialTarget::Window),
            window_size: view
                .window
                .and_then(|entity| self.windows.get(entity).ok())
                .map_or(window_size, |window| {
                    Vec2::new(window.width(), window.height())
                }),
        }
    }

    pub(super) fn measure_world_camera(
        &self,
        input: Ref<'_, TooltipPresentationCamera>,
        materialized: &MaterializedTooltip,
    ) -> Result<(TooltipCameraView<'_>, GlobalTransform, Vec2), TooltipPlacementDecision> {
        let entity = input.camera;
        let mut view = world::compatible_tooltip_camera(
            input,
            materialized,
            &self.cameras,
            &self.windows,
            &self.primary_window,
        )
        .ok_or(TooltipPlacementDecision::Unavailable)?;
        let (transform, changed) = world::current_camera_transform(entity, &self.transforms)
            .unwrap_or((*view.global_transform, false));
        view.inputs_changed |= changed;
        let window_size = view
            .camera
            .logical_target_size()
            .ok_or(TooltipPlacementDecision::Unavailable)?;
        Ok((view, transform, window_size))
    }
}

fn camera_pose_changed(
    mut entity: Entity,
    transforms: &Query<(Ref<Transform>, Option<Ref<ChildOf>>)>,
) -> bool {
    while let Ok((transform, parent)) = transforms.get(entity) {
        if transform.is_changed() {
            return true;
        }
        let Some(parent) = parent else { break };
        if parent.is_changed() {
            return true;
        }
        entity = parent.parent();
    }
    false
}

pub(in crate::widgets::tooltip) fn observe_visible_world_view(
    mut controllers: Query<
        (
            &TooltipPhase,
            &TooltipFor,
            &MaterializedTooltip,
            Ref<TooltipPresentationCamera>,
            &DiegeticPanel,
            &mut TooltipPlacementState,
        ),
        (
            With<TooltipWidthConstraint>,
            Without<TooltipWidthConstraintRequest>,
            Without<WorldTooltipResizeFitPending>,
            Without<WorldTooltipRasterFitAwaitingPlacement>,
        ),
    >,
    source: WorldPlacementCamera,
) {
    for (phase, tooltip_for, materialized, input, panel, mut placement) in &mut controllers {
        let WorldWidthRestore::Watching(natural_size, previous, side) =
            placement.world_width_restore
        else {
            continue;
        };
        if !phase.is_visible()
            || natural_size.x <= panel.width()
            || tooltip_for.target() != materialized.target
        {
            continue;
        }
        if !source.camera_input_changed(&input, previous.target) {
            continue;
        }
        let Ok((view, transform, window_size)) = source.measure_world_camera(input, materialized)
        else {
            continue;
        };
        let current = source.width_trial_view(&view, &transform, window_size);
        if previous != current {
            placement.bypass_change_detection().world_width_restore =
                WorldWidthRestore::Trial(natural_size, current, side);
        }
    }
}

pub(in crate::widgets::tooltip) fn world_width_trial_requested(
    placements: Query<&TooltipPlacementState>,
) -> bool {
    placements
        .iter()
        .any(|placement| placement.world_width_restore.is_trial())
}
