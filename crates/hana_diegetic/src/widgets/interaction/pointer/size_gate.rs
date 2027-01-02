use bevy::camera::visibility::RenderLayers;
use bevy::ecs::change_detection::Tick;
use bevy::ecs::entity::EntityHashMap;
use bevy::ecs::entity::EntityHashSet;
use bevy::ecs::system::SystemParam;
use bevy::prelude::Camera;
use bevy::prelude::Changed;
use bevy::prelude::ChildOf;
use bevy::prelude::Commands;
use bevy::prelude::Component;
use bevy::prelude::DetectChanges;
use bevy::prelude::Entity;
use bevy::prelude::GlobalTransform;
use bevy::prelude::Mat4;
use bevy::prelude::Or;
use bevy::prelude::Query;
use bevy::prelude::Rect;
use bevy::prelude::Ref;
use bevy::prelude::Reflect;
use bevy::prelude::ReflectResource;
use bevy::prelude::Res;
use bevy::prelude::ResMut;
use bevy::prelude::Resource;
use bevy::prelude::Vec2;
use bevy::prelude::Vec3;
use bevy::prelude::With;
use bevy::prelude::Without;

use super::capture::WidgetCaptures;
use crate::BoundingBox;
use crate::ComputedDiegeticPanel;
use crate::ComputedScrollRecord;
use crate::DiegeticPanel;
use crate::layout::VisibleScrollRegion;
use crate::widgets::PanelWidget;
use crate::widgets::PanelWidgets;
use crate::widgets::WidgetHitArea;
use crate::widgets::WidgetOf;
use crate::widgets::anchor::WidgetAnchorRect;

/// Exempts a panel and its descendants from the widget screen-size gate.
#[derive(Component, Debug, Default)]
pub struct SizeGateExempt;

/// Gates pointer picking by the smallest width of a projected hit rectangle.
///
/// Sizes are logical screen points in the picking camera's viewport. Picking
/// and presentation share the decision until projection or capture changes.
/// The zero default disables the gate.
#[derive(Clone, Copy, Debug, Default, Reflect, Resource)]
#[reflect(Resource)]
pub struct WidgetScreenSizeGate {
    /// The gate blocks new presses below this size in logical points.
    inert_below: f32,
}

impl WidgetScreenSizeGate {
    /// Sets the minimum projected size in logical points.
    ///
    /// Zero disables the gate.
    ///
    /// # Panics
    /// Panics if the threshold is negative or nonfinite.
    #[must_use]
    pub const fn new(inert_below: f32) -> Self {
        assert!(
            inert_below.is_finite() && inert_below >= 0.0,
            "size threshold must be finite and nonnegative"
        );
        Self { inert_below }
    }

    /// Whether the measured smaller side meets the threshold.
    ///
    /// The boundary is inclusive. A zero threshold disables the gate.
    #[must_use]
    pub fn accepts(self, logical_smaller_side: f32) -> bool {
        self.disabled()
            || (logical_smaller_side.is_finite() && logical_smaller_side >= self.inert_below)
    }

    fn accepts_visible(self, exemption: Exemption, project: impl FnOnce() -> Option<f32>) -> bool {
        self.disabled()
            || exemption == Exemption::Exempt
            || project().is_some_and(|size| self.accepts(size))
    }

    fn disabled(self) -> bool { self.inert_below == 0.0 }
}

/// The current frame's size decision for each active presentation camera.
///
/// Picking reads its own camera; presentation dims when no camera admits the widget.
/// Hosts may also read this decision to forward an inert control's background
/// to its containing object without measuring the control a second time.
#[derive(Component, Debug, Default, PartialEq, Eq)]
pub struct WidgetSizeEligibility {
    cameras:  Vec<(Entity, bool)>,
    captured: bool,
}

impl WidgetSizeEligibility {
    /// Whether this frame's size decision admits input from the given camera.
    #[must_use]
    pub fn accepts(&self, camera: Entity) -> bool {
        self.cameras
            .iter()
            .any(|(view, accepts)| *view == camera && *accepts)
    }

    pub(in crate::widgets::interaction) fn inert(&self) -> bool {
        // A size change must not cancel a press. Each camera still gates new presses.
        !self.captured
            && !self.cameras.is_empty()
            && self.cameras.iter().all(|(_, accepts)| !accepts)
    }
}

#[derive(PartialEq)]
enum ViewProjection {
    Unavailable,
    Ready(GlobalTransform, Rect, Mat4),
}

#[derive(PartialEq)]
struct ActiveView {
    layers:     RenderLayers,
    projection: ViewProjection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exemption {
    Exempt,
    SubjectToGate,
}

#[derive(PartialEq)]
struct PanelProjection {
    layout:    Tick,
    pose:      GlobalTransform,
    layers:    RenderLayers,
    scale:     f32,
    offsets:   (f32, f32),
    exemption: Exemption,
}

// Both schedules compare inputs with the last run of either schedule.
#[derive(Default, Resource)]
pub(in crate::widgets) struct SizeGateHistory {
    threshold: f32,
    views:     EntityHashMap<ActiveView>,
    panels:    EntityHashMap<PanelProjection>,
    captured:  EntityHashSet,
}

type GateCameras<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Camera,
        Option<&'static GlobalTransform>,
        Option<&'static RenderLayers>,
    ),
>;

impl PanelProjection {
    fn evaluate_widget(
        &self,
        cameras: &GateCameras,
        gate: WidgetScreenSizeGate,
        panel: &DiegeticPanel,
        area: WidgetHitArea,
    ) -> WidgetSizeEligibility {
        let mut decision = WidgetSizeEligibility::default();
        for (view, camera, pose, layers) in cameras {
            if !camera.is_active || !self.layers.intersects(layers.unwrap_or_default()) {
                continue;
            }
            let accepts = match area {
                WidgetHitArea::FullyClipped => false,
                WidgetHitArea::Visible(rect) => gate.accepts_visible(self.exemption, || {
                    pose.and_then(|pose| {
                        projected_smaller_side(rect, panel, &self.pose, camera, pose)
                    })
                }),
            };
            decision.cameras.push((view, accepts));
        }
        decision
    }
}

impl SizeGateHistory {
    fn refresh_captures(
        &mut self,
        captures: &WidgetCaptures,
        is_widget: impl Fn(Entity) -> bool,
    ) -> EntityHashSet {
        let current = || {
            captures
                .captured_widgets()
                .filter(|&entity| is_widget(entity))
        };
        // Each widget can hold only one pointer.
        if current().count() == self.captured.len()
            && current().all(|entity| self.captured.contains(&entity))
        {
            return EntityHashSet::default();
        }
        let next: EntityHashSet = current().collect();
        let changed = self.captured.symmetric_difference(&next).copied().collect();
        self.captured = next;
        changed
    }

    fn refresh_views(&mut self, cameras: &GateCameras) -> RenderLayers {
        let mut changed = RenderLayers::none();
        self.views.retain(|entity, view| {
            let active = cameras
                .get(*entity)
                .is_ok_and(|(_, camera, ..)| camera.is_active);
            if !active {
                changed = changed.union(&view.layers);
            }
            active
        });
        for (entity, camera, pose, layers) in cameras {
            if !camera.is_active {
                continue;
            }
            let projection = match (pose, camera.logical_viewport_rect()) {
                (Some(pose), Some(rect)) => {
                    ViewProjection::Ready(*pose, rect, camera.clip_from_view())
                },
                _ => ViewProjection::Unavailable,
            };
            let next = ActiveView {
                layers: layers.cloned().unwrap_or_default(),
                projection,
            };
            if self.views.get(&entity) == Some(&next) {
                continue;
            }
            changed = changed.union(&next.layers);
            if let Some(old) = self.views.insert(entity, next) {
                changed = changed.union(&old.layers);
            }
        }
        changed
    }
}

#[cfg(test)]
#[derive(Resource, Default)]
pub(in crate::widgets) struct EvaluatedWidgets(pub(super) Vec<Entity>);

pub(in crate::widgets) fn update_size_eligibility(
    size_picking: WidgetSizePicking,
    captures: Res<WidgetCaptures>,
    cameras: GateCameras,
    panels: Query<(
        Entity,
        &DiegeticPanel,
        Ref<ComputedDiegeticPanel>,
        &GlobalTransform,
        Option<&RenderLayers>,
        &PanelWidgets,
    )>,
    widgets: Query<(&PanelWidget, &WidgetOf, Option<&WidgetSizeEligibility>)>,
    changed_widgets: Query<
        &WidgetOf,
        (
            With<PanelWidget>,
            Or<(
                Without<WidgetSizeEligibility>,
                Changed<PanelWidget>,
                Changed<WidgetOf>,
            )>,
        ),
    >,
    mut history: ResMut<SizeGateHistory>,
    mut commands: Commands,
    #[cfg(test)] mut evaluated: Option<ResMut<EvaluatedWidgets>>,
) {
    let gate = size_picking.gate();
    let gate_changed = gate.inert_below.to_bits() != history.threshold.to_bits();
    history.threshold = gate.inert_below;
    let changed_layers = history.refresh_views(&cameras);
    history.panels.retain(|owner, _| panels.contains(*owner));
    let mut affected: EntityHashSet = changed_widgets.iter().map(WidgetOf::panel).collect();
    let capture_changes = history.refresh_captures(&captures, |entity| widgets.contains(entity));
    for &entity in &capture_changes {
        if let Ok((_, relation, _)) = widgets.get(entity) {
            affected.insert(relation.panel());
        }
    }
    for (owner, panel, computed, pose, layers, members) in &panels {
        let previous = history.panels.get(&owner);
        let next = PanelProjection {
            layout:    computed.last_changed(),
            pose:      *pose,
            layers:    layers.cloned().unwrap_or_default(),
            scale:     panel.points_to_world(),
            offsets:   panel.anchor_offsets(),
            exemption: size_picking.exemption(owner),
        };
        let refresh =
            gate_changed || changed_layers.intersects(&next.layers) || previous != Some(&next);
        if !refresh && !affected.contains(&owner) {
            continue;
        }
        let records = computed.widget_records();
        for (index, &entity) in members.iter().enumerate() {
            if !refresh && !changed_widgets.contains(entity) && !capture_changes.contains(&entity) {
                continue;
            }
            let Ok((widget, relation, previous)) = widgets.get(entity) else {
                continue;
            };
            if relation.panel() != owner {
                continue;
            }
            // Reification spawns widgets in record order. A later layout can reorder them.
            let Some(record) = records
                .get(index)
                .filter(|record| record.id() == widget.id())
                .or_else(|| records.iter().find(|record| record.id() == widget.id()))
            else {
                continue;
            };
            #[cfg(test)]
            if let Some(counter) = evaluated.as_mut() {
                counter.0.push(entity);
            }
            let mut decision = next.evaluate_widget(&cameras, gate, panel, record.hit_area());
            decision.captured = history.captured.contains(&entity);
            if previous != Some(&decision) {
                commands.entity(entity).insert(decision);
            }
        }
        history.panels.insert(owner, next);
    }
}

#[derive(SystemParam)]
pub(in crate::widgets) struct WidgetSizePicking<'w, 's> {
    settings: Option<Res<'w, WidgetScreenSizeGate>>,
    cameras:  Query<'w, 's, (&'static Camera, &'static GlobalTransform)>,
    parents:  Query<'w, 's, &'static ChildOf>,
    exempt:   Query<'w, 's, (), With<SizeGateExempt>>,
}

impl WidgetSizePicking<'_, '_> {
    fn gate(&self) -> WidgetScreenSizeGate {
        // HoveredScrollTargets can be used without installing WidgetsPlugin.
        self.settings.as_deref().copied().unwrap_or_default()
    }

    pub(super) fn accepts(
        &self,
        panel_entity: Entity,
        rect: BoundingBox,
        panel: &DiegeticPanel,
        panel_transform: &GlobalTransform,
        camera: Entity,
    ) -> bool {
        self.gate()
            .accepts_visible(self.exemption(panel_entity), || {
                self.projected_size(rect, panel, panel_transform, camera)
            })
    }

    pub(super) fn accepts_scroll(
        &self,
        panel_entity: Entity,
        record: &ComputedScrollRecord,
        panel: &DiegeticPanel,
        panel_transform: &GlobalTransform,
        camera: Entity,
    ) -> bool {
        let VisibleScrollRegion::Visible(rect) = record.visible_region else {
            return false;
        };
        self.accepts(panel_entity, rect, panel, panel_transform, camera)
    }

    fn exemption(&self, panel: Entity) -> Exemption {
        if self.exempt.contains(panel)
            || self
                .parents
                .iter_ancestors(panel)
                .any(|ancestor| self.exempt.contains(ancestor))
        {
            Exemption::Exempt
        } else {
            Exemption::SubjectToGate
        }
    }

    fn projected_size(
        &self,
        rect: BoundingBox,
        panel: &DiegeticPanel,
        panel_transform: &GlobalTransform,
        camera: Entity,
    ) -> Option<f32> {
        let (camera, transform) = self.cameras.get(camera).ok()?;
        projected_smaller_side(rect, panel, panel_transform, camera, transform)
    }
}

/// Project the clipped rectangle in perimeter order. Panel scale, tilt,
/// perspective and the viewport's logical scale all contribute to its width.
fn projected_smaller_side(
    rect: BoundingBox,
    panel: &DiegeticPanel,
    panel_transform: &GlobalTransform,
    camera: &Camera,
    camera_transform: &GlobalTransform,
) -> Option<f32> {
    let anchor_rect = WidgetAnchorRect::new(panel, rect);
    let half = anchor_rect.size() * 0.5;
    let project = |x, y| {
        let local = anchor_rect.panel_offset() + Vec3::new(x, y, 0.0);
        camera
            .world_to_viewport(camera_transform, panel_transform.transform_point(local))
            .ok()
    };
    let corners = [
        project(-half.x, half.y)?,
        project(half.x, half.y)?,
        project(half.x, -half.y)?,
        project(-half.x, -half.y)?,
    ];
    if corners.iter().any(|corner| !corner.is_finite()) {
        return None;
    }
    Some(smallest_quad_width(corners))
}

/// A convex quad's minimum width occurs perpendicular to one of its edges.
/// For a parallelogram this is area / edge length. Taking the farthest vertex
/// from each edge also handles nonparallel opposite edges under perspective.
fn smallest_quad_width(corners: [Vec2; 4]) -> f32 {
    (0..corners.len())
        .map(|index| {
            let start = corners[index];
            let edge = corners[(index + 1) % corners.len()] - start;
            let length = edge.length();
            if length == 0.0 {
                return 0.0;
            }
            corners
                .iter()
                .map(|corner| edge.perp_dot(*corner - start).abs() / length)
                .fold(0.0, f32::max)
        })
        .fold(f32::INFINITY, f32::min)
}
