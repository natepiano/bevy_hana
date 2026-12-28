//! Public panel lifecycle events.

use bevy::prelude::Commands;
use bevy::prelude::Component;
use bevy::prelude::Entity;
use bevy::prelude::EntityEvent;
use bevy::prelude::Mut;
use bevy::prelude::Vec2;

use super::constants::PANEL_RESIZE_EPSILON;
use super::diegetic_panel::ComputedDiegeticPanel;
use super::diegetic_panel::DiegeticPanel;
use crate::layout::LayoutTreeChange;

/// Final panel dimensions for the current layout pass.
///
/// Both sizes use the same units as [`DiegeticPanel::width`] /
/// [`DiegeticPanel::height`]. For screen-space panels, that is logical pixels
/// after screen sizing resolves; for world panels, it is the panel's layout
/// unit after any `Fit` axis has been applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelDimensions {
    /// The visible panel surface size after fixed / fit / percent / grow sizing
    /// has resolved.
    pub resolved_size: Vec2,
    /// The measured size of the panel's layout-tree content.
    pub content_size:  Vec2,
}

impl PanelDimensions {
    pub(super) const fn from_panel(
        panel: &DiegeticPanel,
        computed: &ComputedDiegeticPanel,
    ) -> Self {
        Self {
            resolved_size: Vec2::new(panel.width(), panel.height()),
            content_size:  Vec2::new(computed.content_width(), computed.content_height()),
        }
    }

    fn differs_from(self, other: Self) -> bool {
        let resolved_delta = (self.resolved_size - other.resolved_size).abs();
        let content_delta = (self.content_size - other.content_size).abs();
        resolved_delta.max_element() > PANEL_RESIZE_EPSILON
            || content_delta.max_element() > PANEL_RESIZE_EPSILON
    }
}

/// Fired on a [`DiegeticPanel`] entity when its computed dimensions become
/// available for the first time or change later.
///
/// Observe this when another panel or system depends on a panel's measured
/// size. The event fires after world `Fit` sizing and screen-space sizing have
/// resolved for the frame, before screen-space transforms are positioned.
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct PanelDimensionsChanged {
    /// The panel entity whose dimensions changed.
    pub entity:     Entity,
    /// The newly resolved dimensions.
    pub dimensions: PanelDimensions,
    /// The last emitted dimensions, or `None` for the first valid measurement.
    pub previous:   Option<PanelDimensions>,
}

/// Fired on a [`DiegeticPanel`] entity when its retained panel output changes.
///
/// This is broader than [`PanelDimensionsChanged`]: visual-only edits refresh
/// render commands without changing measured dimensions, and layout-affecting
/// edits may solve to the same dimensions.
#[derive(EntityEvent, Clone, Copy, Debug)]
pub struct PanelChanged {
    /// The panel entity whose retained output changed.
    pub entity: Entity,
    /// The kind of retained output change that occurred.
    pub kind:   PanelChangeKind,
}

/// Why a [`PanelChanged`] event fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelChangeKind {
    /// The panel produced its first retained output.
    Initial,
    /// The panel refreshed render commands without running a full layout solve.
    VisualOnly,
    /// The panel ran a full layout solve.
    LayoutAffecting,
}

impl PanelChangeKind {
    pub(super) const fn from_layout_change(
        change: Option<LayoutTreeChange>,
        had_result: bool,
    ) -> Self {
        if !had_result {
            return Self::Initial;
        }
        match change {
            Some(LayoutTreeChange::VisualOnly) => Self::VisualOnly,
            _ => Self::LayoutAffecting,
        }
    }
}

/// Last panel dimensions emitted through [`PanelDimensionsChanged`].
#[derive(Component, Default)]
pub(crate) struct LastPanelDimensions {
    last: Option<PanelDimensions>,
}

/// Triggers [`PanelDimensionsChanged`] and writes `last` only when the
/// dimensions differ, so an idle panel does not count as changed.
pub(crate) fn trigger_panel_dimensions_changed(
    commands: &mut Commands,
    entity: Entity,
    panel: &DiegeticPanel,
    computed: &ComputedDiegeticPanel,
    last: &mut Mut<LastPanelDimensions>,
) {
    if !computed.is_solved() {
        return;
    }
    let dimensions = PanelDimensions::from_panel(panel, computed);
    let previous = last.last;
    if previous.is_some_and(|previous| !dimensions.differs_from(previous)) {
        return;
    }
    last.last = Some(dimensions);
    commands
        .entity(entity)
        .trigger(move |current_entity| PanelDimensionsChanged {
            entity: current_entity,
            dimensions,
            previous,
        });
}

pub(super) fn trigger_panel_changed(
    commands: &mut Commands,
    entity: Entity,
    kind: PanelChangeKind,
) {
    commands
        .entity(entity)
        .trigger(move |current_entity| PanelChanged {
            entity: current_entity,
            kind,
        });
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use bevy::ecs::change_detection::Tick;
    use bevy::prelude::App;
    use bevy::prelude::DetectChanges;
    use bevy::prelude::MinimalPlugins;

    use super::*;
    use crate::HeadlessLayoutPlugin;
    use crate::LayoutBuilder;
    use crate::Mm;
    use crate::text::DiegeticTextMeasurer;

    const PANEL_WIDTH_MM: f32 = 50.0;
    const WIDER_PANEL_WIDTH_MM: f32 = 80.0;

    fn last_write(app: &App, panel: Entity) -> Tick {
        app.world()
            .entity(panel)
            .get_ref::<LastPanelDimensions>()
            .expect("panel keeps its last dimensions")
            .last_changed()
    }

    #[test]
    fn an_idle_panel_does_not_write_its_last_dimensions() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(DiegeticTextMeasurer::default())
            .add_plugins(HeadlessLayoutPlugin);
        let panel = app
            .world_mut()
            .spawn(
                DiegeticPanel::world()
                    .size(Mm(PANEL_WIDTH_MM), Mm(PANEL_WIDTH_MM))
                    .with_tree(LayoutBuilder::new(PANEL_WIDTH_MM, PANEL_WIDTH_MM).build())
                    .build()
                    .expect("panel builds"),
            )
            .id();
        app.update();
        app.update();
        let settled = last_write(&app, panel);

        app.update();
        assert_eq!(last_write(&app, panel), settled, "an idle frame writes");

        app.world_mut()
            .get_mut::<DiegeticPanel>(panel)
            .expect("panel exists")
            .set_width(WIDER_PANEL_WIDTH_MM);
        app.update();
        assert_ne!(last_write(&app, panel), settled, "a new width is recorded");
    }
}
