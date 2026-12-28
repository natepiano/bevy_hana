//! Lazy panel-owned view position and activity-driven indicator fade.

use std::collections::HashMap;

use bevy::ecs::world::ComponentEntry;
use bevy::ecs::world::EntityWorldMut;
use bevy::prelude::Commands;
use bevy::prelude::Component;
use bevy::prelude::DetectChanges;
use bevy::prelude::DetectChangesMut;
use bevy::prelude::Entity;
use bevy::prelude::On;
use bevy::prelude::Query;
use bevy::prelude::Ref;
use bevy::prelude::Res;
use bevy::prelude::Time;
use bevy::prelude::With;
use bevy::prelude::Without;

mod fade;
mod thumb;
mod thumb_style;

pub(crate) use thumb::ThumbLook;
pub(crate) use thumb::solve_indicator;

use self::fade::IndicatorFade;
use super::constants::SCROLL_REST_DISTANCE;
use super::events::PanelChanged;
use super::scroll::ComputedScrollRecord;
use super::scroll_motion::ScrollBounds;
use super::scroll_motion::ScrollInput;
use super::scroll_motion::ScrollMotion;
use crate::ComputedDiegeticPanel;
use crate::DiegeticPanel;
use crate::LayoutTree;
use crate::PanelElementId;
use crate::SolvedScrollIndicator;
use crate::layout::ScrollDrive;
use crate::layout::ScrollRestEdge;
use crate::layout::ScrollSolveInput;
use crate::layout::ScrollViewSolve;

/// A pin is independent of content arriving below it; a following view is not.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ScrollViewPosition {
    PinnedFromStart(f32),
    FollowingEnd,
}

/// One view, allocated only when wheel input first reaches overflowing content.
#[derive(Clone, Debug, PartialEq)]
struct ScrollViewState {
    id:               PanelElementId,
    position:         ScrollViewPosition,
    content_origin_y: f32,
    motion:           ScrollMotion,
    indicator:        IndicatorFade,
}

/// The identity used to carry an authored thumb across solves.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum AuthoredScrollId {
    Named(PanelElementId),
    /// Unnamed views keep their scroll history by position.
    /// A view that can move among siblings needs a `PanelElementId`.
    Positional(usize),
}

impl AuthoredScrollId {
    pub(crate) fn new(id: Option<&PanelElementId>, element_index: usize) -> Self {
        id.cloned()
            .map_or(Self::Positional(element_index), Self::Named)
    }
}

/// The last offset that started thumb motion and the current look.
#[derive(Clone, Copy)]
pub(crate) struct AuthoredThumbSolve {
    motion_origin_points: f32,
    look:                 ThumbLook,
}

/// Fade state for an author-driven view, including while its content fits.
#[derive(Clone, Debug, PartialEq)]
struct AuthoredView {
    motion_origin_points: f32,
    indicator:            IndicatorFade,
}

#[derive(Component, Default)]
pub(crate) struct PanelScrollViews {
    views:    Vec<ScrollViewState>,
    authored: HashMap<AuthoredScrollId, AuthoredView>,
}

fn authored_offset_moved(previous_points: f32, current_points: f32) -> bool {
    (current_points - previous_points).abs() > SCROLL_REST_DISTANCE
}

/// Enables frame work only while motion runs or a thumb is not yet quiet.
#[derive(Component)]
pub(crate) struct ScrollViewsInMotion;

impl ScrollViewState {
    const fn offset(&self, max: f32) -> f32 {
        match self.position {
            ScrollViewPosition::PinnedFromStart(offset) => offset.clamp(0.0, max),
            ScrollViewPosition::FollowingEnd => max,
        }
    }

    fn bounds(&self, record: &ComputedScrollRecord) -> ScrollBounds {
        let max = record.extent.max_offset().y;
        ScrollBounds {
            offset: self.offset(max),
            max,
            viewport: record.extent.viewport.y,
        }
    }

    fn move_by(&mut self, delta: f32, at: ScrollBounds) {
        let offset = (at.offset + delta).clamp(0.0, at.max);
        if delta != 0.0 {
            self.position = if (at.max - offset).abs() <= SCROLL_REST_DISTANCE {
                ScrollViewPosition::FollowingEnd
            } else {
                ScrollViewPosition::PinnedFromStart(offset)
            };
        }
    }
}

impl PanelScrollViews {
    pub(crate) fn input(&mut self, record: &ComputedScrollRecord, input: ScrollInput) {
        let index = self
            .views
            .iter()
            .position(|view| view.id == record.id)
            .unwrap_or_else(|| {
                self.views.push(ScrollViewState {
                    id:               record.id.clone(),
                    position:         if (record.extent.max_offset().y - record.offset.y).abs()
                        <= SCROLL_REST_DISTANCE
                    {
                        ScrollViewPosition::FollowingEnd
                    } else {
                        ScrollViewPosition::PinnedFromStart(record.offset.y)
                    },
                    content_origin_y: record.content_origin_y,
                    motion:           ScrollMotion::default(),
                    indicator:        IndicatorFade::default(),
                });
                self.views.len() - 1
            });
        let view = &mut self.views[index];
        let at = view.bounds(record);
        let (ScrollInput::Notches { distance } | ScrollInput::Pixels { distance, .. }) = input;
        // A bounds clamp can put a pin at the end before this input moves it.
        if distance > 0.0 && at.offset >= at.max {
            view.position = ScrollViewPosition::FollowingEnd;
        }
        let delta = view.motion.input(input, at);
        view.move_by(delta, at);
        view.indicator.show_full();
    }

    pub(super) fn solve_input(
        &self,
        scale: f32,
        tree: &crate::LayoutTree,
        input: &mut ScrollSolveInput,
    ) {
        for view in &self.views {
            input.views.insert(
                view.id.clone(),
                ScrollViewSolve {
                    offset_points:     match view.position {
                        // The next solve may have more content than the previous one.
                        ScrollViewPosition::FollowingEnd => f32::MAX,
                        ScrollViewPosition::PinnedFromStart(offset) => {
                            let removed = (tree.scroll_content_origin_y(&view.id) / scale
                                - view.content_origin_y)
                                .max(0.0);
                            (offset - removed).max(0.0) * scale
                        },
                    },
                    overscroll_points: view.motion.overscroll * scale,
                },
            );
        }
        for (id, view) in &self.authored {
            input.authored_thumbs.insert(
                id.clone(),
                AuthoredThumbSolve {
                    motion_origin_points: view.motion_origin_points,
                    look:                 view.indicator.look(),
                },
            );
        }
        for view in &self.views {
            let look = view.indicator.look();
            if look != ThumbLook::Quiet {
                input.thumb_looks.insert(view.id.clone(), look);
            }
        }
    }

    /// Whether any author-driven thumb is not yet quiet.
    fn has_authored_motion(&self) -> bool {
        self.authored
            .values()
            .any(|view| view.indicator.look() != ThumbLook::Quiet)
    }

    /// Retain the applied clamp, without turning a clamped pin into a tail follower.
    pub(super) fn reconcile(&mut self, computed: &ComputedDiegeticPanel, tree: &crate::LayoutTree) {
        self.reconcile_authored_thumbs(computed, tree);
        self.views.retain_mut(|view| {
            let Some(record) = computed
                .scroll_records()
                .iter()
                .find(|record| record.id == view.id)
            else {
                return false;
            };
            let ScrollDrive::Library(edge) = tree.element_scroll_drive(record.element_index) else {
                return false;
            };
            if let ScrollViewPosition::PinnedFromStart(offset) = &mut view.position {
                *offset =
                    (*offset - (record.content_origin_y - view.content_origin_y).max(0.0)).max(0.0);
            }
            view.content_origin_y = record.content_origin_y;
            if record.extent.max_offset().y <= 0.0 {
                view.position = match edge {
                    ScrollRestEdge::Start => ScrollViewPosition::PinnedFromStart(0.0),
                    ScrollRestEdge::End => ScrollViewPosition::FollowingEnd,
                };
                view.motion = ScrollMotion::default();
                view.indicator.rest();
            } else if let ScrollViewPosition::PinnedFromStart(offset) = &mut view.position
                && *offset > record.extent.max_offset().y
            {
                // Only a bounds clamp cancels motion; unit round trips can
                // lower the applied offset by one ULP during an ordinary coast.
                *offset = record.offset.y;
                view.motion = ScrollMotion::default();
            }
            true
        });
    }

    /// Keep the motion origin until the applied offset moves far enough.
    /// Fitting views store their offset for the first solve that overflows.
    fn reconcile_authored_thumbs(&mut self, computed: &ComputedDiegeticPanel, tree: &LayoutTree) {
        let Some(solved) = computed.layout().solved() else {
            self.authored.clear();
            return;
        };
        let mut previous = std::mem::take(&mut self.authored);
        self.authored = solved
            .scrolls
            .iter()
            .filter(|scroll| tree.is_authored_vertical_scroll(scroll.element_index))
            .map(|scroll| {
                let id = AuthoredScrollId::new(
                    tree.element_id(scroll.element_index),
                    scroll.element_index,
                );
                let offset_points = scroll.offset_points.y;
                let mut view = previous.remove(&id).unwrap_or_else(|| AuthoredView {
                    motion_origin_points: offset_points,
                    indicator:            IndicatorFade::default(),
                });
                if scroll.indicator == SolvedScrollIndicator::Hidden {
                    view.motion_origin_points = offset_points;
                    view.indicator.rest();
                } else if authored_offset_moved(view.motion_origin_points, offset_points) {
                    view.motion_origin_points = offset_points;
                    view.indicator.show_full();
                }
                (id, view)
            })
            .collect();
    }
}

pub(crate) fn solved_thumb_look(
    input: &ScrollSolveInput,
    drive: ScrollDrive,
    id: Option<&PanelElementId>,
    element_index: usize,
    offset_points: f32,
) -> ThumbLook {
    match drive {
        ScrollDrive::Author => {
            let id = AuthoredScrollId::new(id, element_index);
            input
                .authored_thumbs
                .get(&id)
                .map_or(ThumbLook::Quiet, |previous| {
                    if authored_offset_moved(previous.motion_origin_points, offset_points) {
                        ThumbLook::Full
                    } else {
                        previous.look
                    }
                })
        },
        ScrollDrive::Library(_) => id
            .and_then(|id| input.thumb_looks.get(id))
            .copied()
            .unwrap_or(ThumbLook::Quiet),
    }
}

#[derive(PartialEq, Eq)]
enum LayoutUpdate {
    Unchanged,
    Changed,
}

#[derive(PartialEq, Eq)]
enum ScrollActivity {
    AtRest,
    Active,
}

/// Runs only while a marker exists; idle panels are neither touched nor solved.
pub(super) fn advance_scroll_views(
    time: Res<Time>,
    mut panels: Query<
        (Entity, &mut PanelScrollViews, &ComputedDiegeticPanel),
        With<ScrollViewsInMotion>,
    >,
    mut commands: Commands,
) {
    for (entity, mut views, computed) in &mut panels {
        let mut update = LayoutUpdate::Unchanged;
        let mut activity = ScrollActivity::AtRest;
        let views_unchanged = views.bypass_change_detection();
        for view in views_unchanged.authored.values_mut() {
            let previous = view.indicator.look();
            view.indicator.step(time.delta(), false);
            if view.indicator.look() != previous {
                update = LayoutUpdate::Changed;
            }
        }
        if views_unchanged.has_authored_motion() {
            activity = ScrollActivity::Active;
        }
        for view in &mut views_unchanged.views {
            let previous = (view.position, view.motion.overscroll, view.indicator.look());
            if let Some(record) = computed
                .scroll_records()
                .iter()
                .find(|record| record.id == view.id)
            {
                let at = view.bounds(record);
                let delta = view.motion.step(time.delta_secs(), at);
                view.move_by(delta, at);
                view.indicator.step(time.delta(), !view.motion.is_at_rest());
            } else {
                view.motion = ScrollMotion::default();
                view.indicator.rest();
            }
            if (view.position, view.motion.overscroll, view.indicator.look()) != previous {
                update = LayoutUpdate::Changed;
            }
            if !view.motion.is_at_rest() || view.indicator.look() != ThumbLook::Quiet {
                activity = ScrollActivity::Active;
            }
        }
        if update == LayoutUpdate::Changed {
            views.set_changed();
        }
        if activity == ScrollActivity::AtRest {
            commands.entity(entity).remove::<ScrollViewsInMotion>();
        }
    }
}

/// Start the fade for moved thumbs and seed history for new authored views.
pub(super) fn sync_authored_thumbs(
    changed: On<PanelChanged>,
    panels: Query<
        (
            &DiegeticPanel,
            Ref<ComputedDiegeticPanel>,
            Option<&PanelScrollViews>,
        ),
        Without<ScrollViewsInMotion>,
    >,
    mut commands: Commands,
) {
    let entity = changed.event().entity;
    let Ok((panel, computed, views)) = panels.get(entity) else {
        return;
    };
    match views {
        Some(views) if views.has_authored_motion() => {
            commands.entity(entity).try_insert(ScrollViewsInMotion);
        },
        Some(_) => {},
        None => {
            let mut views = PanelScrollViews::default();
            views.reconcile_authored_thumbs(&computed, panel.tree());
            if !views.authored.is_empty() {
                let solved_at = computed.last_changed();
                commands
                    .entity(entity)
                    .queue_silenced(move |mut entity: EntityWorldMut<'_>| {
                        if let ComponentEntry::Vacant(entry) = entity.entry::<PanelScrollViews>() {
                            // The history comes from this solve and needs no new solve.
                            entry.insert(views).into_mut().set_last_changed(solved_at);
                        }
                    });
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::ecs::schedule::common_conditions::any_with_component;
    use bevy::ecs::system::RunSystemOnce;
    use bevy::input::touch::TouchPhase;
    use bevy::prelude::App;
    use bevy::prelude::MinimalPlugins;
    use bevy::time::TimeUpdateStrategy;

    use super::thumb_style::INDICATOR_QUIET_CONTRAST;
    use super::thumb_style::INDICATOR_QUIET_WIDTH;
    use super::*;
    use crate::DiegeticPanel;
    use crate::DiegeticPanelCommands;
    use crate::DiegeticTextMeasurer;
    use crate::El;
    use crate::HeadlessLayoutPlugin;
    use crate::LayoutBuilder;
    use crate::Pt;
    use crate::Sizing;
    use crate::panel::scroll::ScrollIndicatorState;

    fn retained_rows_tree(first: usize, origin: f32, edge: ScrollRestEdge) -> crate::LayoutTree {
        let root = El::column().width(Sizing::GROW).height(Sizing::GROW);
        let root = match edge {
            ScrollRestEdge::Start => root.scroll_view("retained"),
            ScrollRestEdge::End => root.scroll_view_from_end("retained"),
        };
        let mut builder = LayoutBuilder::with_root(root.scroll_content_origin_y(origin));
        for row in first..20 {
            builder.with(
                El::new()
                    .id(format!("row-{row}"))
                    .height(Sizing::fixed(20.0)),
                |_| {},
            );
        }
        builder.build()
    }

    fn retained_rows_panel(edge: ScrollRestEdge) -> Result<(App, Entity), String> {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(DiegeticTextMeasurer::default())
            .add_plugins(HeadlessLayoutPlugin);
        // Millimetres exercise origin conversion independently of layout points.
        let panel = app
            .world_mut()
            .spawn(
                DiegeticPanel::world()
                    .size(crate::Mm(100.0), crate::Mm(100.0))
                    .with_tree(retained_rows_tree(0, 0.0, edge))
                    .build()
                    .map_err(|error| hana_kana::error_chain(&error).to_string())?,
            )
            .id();
        app.update();
        Ok((app, panel))
    }

    fn retained_scroll(app: &App, panel: Entity) -> Result<&ComputedScrollRecord, String> {
        app.world()
            .get::<ComputedDiegeticPanel>(panel)
            .and_then(|computed| computed.scroll_records().first())
            .ok_or_else(|| "missing retained scroll view".to_owned())
    }

    fn retained_row_y(app: &App, panel: Entity, row: usize) -> Result<f32, String> {
        let authored = app
            .world()
            .get::<DiegeticPanel>(panel)
            .ok_or("missing panel")?;
        let computed = app
            .world()
            .get::<ComputedDiegeticPanel>(panel)
            .ok_or("missing layout")?;
        let record = retained_scroll(app, panel)?;
        let id = PanelElementId::named(format!("row-{row}"));
        let index = authored
            .tree()
            .children_of(record.element_index)
            .iter()
            .find(|&&index| authored.tree().element_id(index) == Some(&id))
            .ok_or("missing retained row")?;
        Ok(computed
            .layout()
            .solved()
            .ok_or("missing solved layout")?
            .computed[*index]
            .bounds
            .y)
    }

    fn replace_retained_rows(
        app: &mut App,
        panel: Entity,
        first: usize,
        origin: f32,
        edge: ScrollRestEdge,
    ) -> Result<(), String> {
        app.world_mut()
            .commands()
            .set_tree(panel, retained_rows_tree(first, origin, edge))
            .map_err(|error| hana_kana::error_chain(&error).to_string())?;
        app.update();
        Ok(())
    }

    #[test]
    fn a_pinned_scroll_view_preserves_retained_rows_when_its_content_origin_grows()
    -> Result<(), String> {
        let (mut app, panel) = retained_rows_panel(ScrollRestEdge::Start)?;
        let mut views = PanelScrollViews::default();
        views.input(
            retained_scroll(&app, panel)?,
            ScrollInput::Pixels {
                distance: 100.0,
                phase:    TouchPhase::Moved,
            },
        );
        app.world_mut().entity_mut(panel).insert(views);
        app.update();
        assert!((retained_scroll(&app, panel)?.offset.y - 100.0).abs() < 0.001);
        let row_y = retained_row_y(&app, panel, 5)?;
        replace_retained_rows(&mut app, panel, 4, 80.0, ScrollRestEdge::Start)?;
        let record = retained_scroll(&app, panel)?;
        assert!((record.offset.y - 20.0).abs() < 0.001);
        // Both views start on row 5: five original rows, or one retained row.
        assert!((record.content_origin_y + record.offset.y - 100.0).abs() < 0.001);
        assert!((retained_row_y(&app, panel, 5)? - row_y).abs() < 0.001);
        replace_retained_rows(&mut app, panel, 8, 160.0, ScrollRestEdge::Start)?;
        assert_eq!(retained_scroll(&app, panel)?.offset.y, 0.0);
        let solves = app
            .world()
            .get::<ComputedDiegeticPanel>(panel)
            .ok_or("missing solved panel")?
            .layout_solves();
        for _ in 0..120 {
            app.update();
        }
        assert_eq!(
            app.world()
                .get::<ComputedDiegeticPanel>(panel)
                .ok_or("missing solved panel")?
                .layout_solves(),
            solves
        );
        Ok(())
    }

    #[test]
    fn a_pinned_scroll_view_keeps_its_offset_when_its_content_origin_drops() -> Result<(), String> {
        let (mut app, panel) = retained_rows_panel(ScrollRestEdge::Start)?;
        let mut views = PanelScrollViews::default();
        views.input(
            retained_scroll(&app, panel)?,
            ScrollInput::Pixels {
                distance: 100.0,
                phase:    TouchPhase::Moved,
            },
        );
        app.world_mut().entity_mut(panel).insert(views);
        app.update();
        replace_retained_rows(&mut app, panel, 4, 80.0, ScrollRestEdge::Start)?;
        let offset = retained_scroll(&app, panel)?.offset;
        assert!((offset.y - 20.0).abs() < 0.001);
        replace_retained_rows(&mut app, panel, 4, 0.0, ScrollRestEdge::Start)?;
        assert_eq!(retained_scroll(&app, panel)?.offset, offset);
        // Another solve verifies the retained pin, as well as the first projection.
        replace_retained_rows(&mut app, panel, 5, 0.0, ScrollRestEdge::Start)?;
        assert_eq!(retained_scroll(&app, panel)?.offset, offset);
        Ok(())
    }

    #[test]
    fn an_end_following_scroll_view_keeps_following_when_its_content_origin_grows()
    -> Result<(), String> {
        let (mut app, panel) = retained_rows_panel(ScrollRestEdge::End)?;
        let mut views = PanelScrollViews::default();
        for distance in [-20.0, 20.0] {
            views.input(
                retained_scroll(&app, panel)?,
                ScrollInput::Pixels {
                    distance,
                    phase: TouchPhase::Moved,
                },
            );
        }
        app.world_mut().entity_mut(panel).insert(views);
        app.update();
        replace_retained_rows(&mut app, panel, 2, 40.0, ScrollRestEdge::End)?;
        let record = retained_scroll(&app, panel)?;
        assert!((record.offset.y - record.extent.max_offset().y).abs() < 0.001);
        assert_eq!(
            app.world()
                .get::<PanelScrollViews>(panel)
                .ok_or("missing used scroll state")?
                .views[0]
                .position,
            ScrollViewPosition::FollowingEnd
        );
        replace_retained_rows(&mut app, panel, 4, 80.0, ScrollRestEdge::End)?;
        let record = retained_scroll(&app, panel)?;
        assert!((record.offset.y - record.extent.max_offset().y).abs() < 0.001);
        Ok(())
    }

    #[test]
    fn an_idle_scroll_view_runs_no_solve() -> Result<(), String> {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(DiegeticTextMeasurer::default())
            .add_plugins(HeadlessLayoutPlugin);
        let mut builder = LayoutBuilder::with_root(
            El::column()
                .width(Sizing::GROW)
                .height(Sizing::GROW)
                .scroll_view("idle"),
        );
        for _ in 0..20 {
            builder.with(
                El::new().width(Sizing::GROW).height(Sizing::fixed(20.0)),
                |_| {},
            );
        }
        let panel = app
            .world_mut()
            .spawn(
                DiegeticPanel::world()
                    .size(Pt(100.0), Pt(100.0))
                    .with_tree(builder.build())
                    .build()
                    .map_err(|error| hana_kana::error_chain(&error).to_string())?,
            )
            .id();
        app.update();
        let solves = app
            .world()
            .get::<ComputedDiegeticPanel>(panel)
            .ok_or("missing solved panel")?
            .layout_solves();
        for _ in 0..120 {
            app.update();
        }
        assert_eq!(
            app.world()
                .get::<ComputedDiegeticPanel>(panel)
                .ok_or("missing solved panel")?
                .layout_solves(),
            solves
        );
        assert!(app.world().get::<PanelScrollViews>(panel).is_none());
        assert!(app.world().get::<ScrollViewsInMotion>(panel).is_none());

        // A used view must also stop requesting solves once its fade ends.
        let mut views = PanelScrollViews::default();
        views.input(
            &app.world()
                .get::<ComputedDiegeticPanel>(panel)
                .ok_or("missing scroll record")?
                .scroll_records()[0],
            ScrollInput::Pixels {
                distance: 20.0,
                phase:    TouchPhase::Ended,
            },
        );
        app.world_mut()
            .entity_mut(panel)
            .insert((views, ScrollViewsInMotion));
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
            1.0 / 120.0,
        )));
        for _ in 0..240 {
            app.update();
        }
        assert!(app.world().get::<ScrollViewsInMotion>(panel).is_none());
        let solves = app
            .world()
            .get::<ComputedDiegeticPanel>(panel)
            .ok_or("missing solved panel")?
            .layout_solves();
        for _ in 0..120 {
            app.update();
        }
        assert_eq!(
            app.world()
                .get::<ComputedDiegeticPanel>(panel)
                .ok_or("missing solved panel")?
                .layout_solves(),
            solves
        );
        Ok(())
    }

    #[test]
    fn scroll_repair_removing_the_panel_role_discards_motion_and_position() -> Result<(), String> {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(DiegeticTextMeasurer::default())
            .add_plugins(HeadlessLayoutPlugin);
        let mut builder = LayoutBuilder::with_root(
            El::column()
                .width(Sizing::GROW)
                .height(Sizing::GROW)
                .scroll_view("body"),
        );
        for _ in 0..20 {
            builder.with(El::new().height(Sizing::fixed(20.0)), |_| {});
        }
        let authored = DiegeticPanel::world()
            .size(Pt(100.0), Pt(100.0))
            .with_tree(builder.build())
            .build()
            .map_err(|error| hana_kana::error_chain(&error).to_string())?;
        let panel = app.world_mut().spawn(authored.clone()).id();
        app.update();
        let mut views = PanelScrollViews::default();
        views.input(
            &app.world()
                .get::<ComputedDiegeticPanel>(panel)
                .ok_or("missing computed panel")?
                .scroll_records()[0],
            ScrollInput::Notches { distance: 45.0 },
        );
        app.world_mut()
            .entity_mut(panel)
            .insert((views, ScrollViewsInMotion));
        app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs_f32(
            1.0 / 120.0,
        )));
        app.update();
        assert!(
            !app.world()
                .get::<PanelScrollViews>(panel)
                .ok_or("missing scroll state")?
                .views[0]
                .motion
                .is_at_rest()
        );
        app.world_mut().entity_mut(panel).remove::<DiegeticPanel>();
        app.world_mut().flush();
        assert!(app.world().get::<PanelScrollViews>(panel).is_none());
        assert!(app.world().get::<ScrollViewsInMotion>(panel).is_none());
        assert!(
            !app.world_mut()
                .run_system_once(any_with_component::<ScrollViewsInMotion>)
                .map_err(|error| error.to_string())?
        );
        app.update();
        app.world_mut().entity_mut(panel).insert(authored);
        app.update();
        let computed = app
            .world()
            .get::<ComputedDiegeticPanel>(panel)
            .ok_or("missing reinserted panel")?;
        assert_eq!(computed.scroll_records()[0].offset.y, 0.0);
        // The discarded state leaves the quiet resting thumb, not the full one.
        let ScrollIndicatorState::Shown { thumb, opacity } = computed.scroll_records()[0].indicator
        else {
            return Err("overflowing content at rest shows the quiet thumb".to_owned());
        };
        assert_eq!(thumb.width, INDICATOR_QUIET_WIDTH);
        assert_eq!(opacity, INDICATOR_QUIET_CONTRAST);
        Ok(())
    }
}
