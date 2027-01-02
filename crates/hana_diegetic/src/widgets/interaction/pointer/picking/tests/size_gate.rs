use std::mem::swap;

use bevy::camera::RenderTarget;
use bevy::camera::RenderTargetInfo;
use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::RunSystemOnce;
use bevy::input::mouse::MouseScrollUnit;
use bevy::input::touch::TouchPhase;
use bevy::picking::events::PointerPress;
use bevy::picking::hover::PickingInteraction;
use bevy::picking::pointer::PointerAction;
use bevy::picking::pointer::PointerButton;
use bevy::picking::pointer::PointerId;
use bevy::picking::pointer::PointerInput;
use bevy::picking::pointer::PointerLocation;
use bevy::prelude::Camera;
use bevy::prelude::ChildOf;
use bevy::prelude::Entity;
use bevy::prelude::GlobalTransform;
use bevy::prelude::On;
use bevy::prelude::PointerScroll;
use bevy::prelude::ResMut;
use bevy::prelude::Resource;
use bevy::prelude::Transform;
use bevy::prelude::UVec2;
use bevy::prelude::Vec2;
use bevy::prelude::Vec3;
use bevy::prelude::Window;
use bevy::prelude::With;
use bevy::window::WindowRef;

use super::ButtonLifecycle;
use super::PickingScene;
use super::build_picking_scene;
use super::dispatch_button_click;
use super::hover_state;
use super::pointer_location;
use super::record_center_world;
use super::resolve_hover;
use super::resolve_widget;
use super::spawn_picking_panel;
use super::widget_record;
use crate::DiegeticPanel;
use crate::El;
use crate::HoveredScrollTargets;
use crate::LayoutBuilder;
use crate::Mm;
use crate::PanelScrolled;
use crate::PanelWidget;
use crate::PanelWidgets;
use crate::PointerScrollTarget;
use crate::SizeGateExempt;
use crate::Slider;
use crate::SliderState;
use crate::WidgetScreenSizeGate;
use crate::WidgetSizeEligibility;
use crate::widgets::WidgetCaptures;
use crate::widgets::WidgetHitArea;
use crate::widgets::interaction::pointer::size_gate::EvaluatedWidgets;

const MINIMUM_SIZE: f32 = 12.0;
const JUST_ABOVE: f32 = 12.5;
const LIVE_SIZE: f32 = MINIMUM_SIZE + 1.0;
const INERT_SIZE: f32 = MINIMUM_SIZE - 1.0;
const TEST_GATE: WidgetScreenSizeGate = WidgetScreenSizeGate::new(MINIMUM_SIZE);
const PHYSICAL_VIEWPORT: UVec2 = UVec2::splat(1000);
const SCALE_FACTOR: f32 = 2.0;
const LOGICAL_HEIGHT: f32 = 500.0;
const PROJECTION_ROUNDING_MARGIN_LOGICAL_PT: f32 = 0.001;

#[derive(Default, Resource)]
struct OwnerPresses(Vec<Entity>);

fn size_scene() -> PickingScene {
    let mut scene = build_picking_scene();
    scene.app.insert_resource(TEST_GATE);
    scene.app.init_resource::<OwnerPresses>();
    let owner = scene.app.world_mut().spawn(Transform::default()).id();
    scene.app.world_mut().entity_mut(owner).observe(
        |press: On<PointerPress>, mut presses: ResMut<OwnerPresses>| {
            presses.0.push(press.original_event_target());
        },
    );
    scene
        .app
        .world_mut()
        .entity_mut(scene.panel)
        .insert(ChildOf(owner));
    scene
}

fn set_screen_size(scene: &mut PickingScene, size: f32) {
    let panel = scene
        .app
        .world()
        .get::<DiegeticPanel>(scene.panel)
        .expect("panel");
    let rect = widget_record(&scene.app, scene.panel, "target").rect();
    let world_side = rect.width.min(rect.height) * panel.points_to_world();
    // Keep projection rounding above inclusive boundaries.
    // size_gate_accepts_exact_minimum tests the exact values.
    let half_height =
        world_side * LOGICAL_HEIGHT / (size + PROJECTION_ROUNDING_MARGIN_LOGICAL_PT) * 0.5;
    let mut camera = scene.app.world_mut().entity_mut(scene.camera);
    let mut data = camera.get_mut::<Camera>().expect("camera");
    data.computed.target_info = Some(RenderTargetInfo {
        physical_size: PHYSICAL_VIEWPORT,
        scale_factor:  SCALE_FACTOR,
    });
    data.computed.clip_from_view = bevy::math::proj::orthographic(
        -half_height,
        half_height,
        -half_height,
        half_height,
        0.1,
        10.0,
    );
    camera.insert(Transform::from_xyz(0.0, 0.0, 1.0));
    scene.app.update();
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Still,
    Layout,
    ExchangeIds,
    RemoveDecision,
    MoveCamera,
    DisableGate,
    EnableGate,
    Exempt,
    RemoveExemption,
    Deactivate,
    Reactivate,
    Reparent,
}

fn gate_panel(target_height: f32) -> DiegeticPanel {
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(El::new().size(20.0, 10.0).button("back"), |_| {});
    layout.with(El::new().size(20.0, target_height).button("target"), |_| {});
    DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("gate panel")
}

impl Change {
    fn apply(self, scene: &mut PickingScene, parent: Entity, exempt: Entity) {
        let world = scene.app.world_mut();
        match self {
            Self::Still => {},
            Self::Layout => {
                world.entity_mut(scene.panel).insert(gate_panel(5.0));
            },
            Self::ExchangeIds => {
                let mut widgets = world.query::<&mut PanelWidget>();
                let [mut target, mut back] = widgets
                    .get_many_mut(world, [scene.widget, scene.back])
                    .expect("two live widgets");
                swap(&mut *target, &mut *back);
            },
            Self::RemoveDecision => {
                world
                    .entity_mut(scene.widget)
                    .remove::<WidgetSizeEligibility>();
            },
            Self::MoveCamera => {
                let behind = Transform::from_xyz(0.0, 0.0, -1.0);
                world
                    .entity_mut(scene.camera)
                    .insert((behind, GlobalTransform::from(behind)));
            },
            Self::DisableGate => world.insert_resource(WidgetScreenSizeGate::default()),
            Self::EnableGate => world.insert_resource(TEST_GATE),
            Self::Exempt => {
                world.entity_mut(parent).insert(SizeGateExempt);
            },
            Self::RemoveExemption => {
                world.entity_mut(parent).remove::<SizeGateExempt>();
            },
            Self::Deactivate | Self::Reactivate => {
                world
                    .get_mut::<Camera>(scene.camera)
                    .expect("camera")
                    .is_active = matches!(self, Self::Reactivate);
            },
            Self::Reparent => {
                world.entity_mut(scene.panel).insert(ChildOf(exempt));
            },
        }
    }
}

#[test]
fn size_gate_evaluates_only_affected_widgets() {
    let mut scene = size_scene();
    let other = spawn_picking_panel(&mut scene.app);
    let world = scene.app.world_mut();
    world.entity_mut(other).insert(RenderLayers::layer(1));
    world.entity_mut(scene.panel).insert(gate_panel(10.0));
    let parent = world.get::<ChildOf>(scene.panel).expect("owner").parent();
    let exempt = world.spawn((Transform::default(), SizeGateExempt)).id();
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    scene.back = resolve_widget(&mut scene.app, scene.panel, "back");
    set_screen_size(&mut scene, LIVE_SIZE);
    scene.app.update();
    let mut first = [scene.widget, scene.back];
    first.sort_unstable();
    let mut both = scene
        .app
        .world()
        .get::<PanelWidgets>(other)
        .expect("widgets")
        .to_vec();
    both.extend(first);
    both.sort_unstable();
    // Each registration observes the same in-place exchange through Changed<PanelWidget>.
    let exchanged = [first[0], first[0], first[1], first[1]];
    scene.app.init_resource::<EvaluatedWidgets>();

    for (change, expected, accepts, inert) in [
        (Change::Still, &[][..], true, false),
        (Change::Layout, &first, false, true),
        (Change::ExchangeIds, &exchanged, true, false),
        (Change::RemoveDecision, &[scene.widget], true, false),
        (Change::MoveCamera, &first, false, true),
        (Change::DisableGate, &both, true, false),
        (Change::EnableGate, &both, false, true),
        (Change::Exempt, &first, true, false),
        (Change::RemoveExemption, &first, false, true),
        (Change::Deactivate, &first, false, false),
        (Change::Reactivate, &first, false, true),
        (Change::Reparent, &first, true, false),
    ] {
        change.apply(&mut scene, parent, exempt);
        scene.app.update();
        let world = scene.app.world_mut();
        let mut evaluated = world.resource_mut::<EvaluatedWidgets>();
        evaluated.0.sort_unstable();
        assert_eq!(evaluated.0, expected, "{change:?}");
        evaluated.0.clear();
        let decision = world
            .get::<WidgetSizeEligibility>(scene.widget)
            .expect("decision");
        assert_eq!(decision.accepts(scene.camera), accepts, "{change:?}");
        assert_eq!(decision.inert(), inert, "{change:?}");
        if matches!(change, Change::ExchangeIds) {
            let back = world
                .get::<WidgetSizeEligibility>(scene.back)
                .expect("second decision");
            assert!(back.inert());
        }
    }
}

fn press(scene: &mut PickingScene) {
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(scene, origin);
    let location = pointer_location(&mut scene.app, scene.pointer);
    scene.app.world_mut().write_message(PointerInput::new(
        scene.pointer,
        location,
        PointerAction::Press(PointerButton::Primary),
    ));
    scene.app.update();
}

#[test]
fn size_gate_under_threshold_press_reaches_owner_without_capture() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    press(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().pressed, 0);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
    assert!(
        scene
            .app
            .world()
            .resource::<WidgetCaptures>()
            .widget(scene.pointer)
            .is_none()
    );
}

#[test]
fn size_gate_live_threshold_button_takes_press_and_capture() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    set_screen_size(&mut scene, LIVE_SIZE);
    press(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().pressed, 1);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        Vec::<Entity>::new()
    );
    assert_eq!(
        scene
            .app
            .world()
            .resource::<WidgetCaptures>()
            .widget(scene.pointer),
        Some(scene.widget)
    );
}

#[test]
fn size_gate_accepts_exact_minimum() {
    assert!(TEST_GATE.accepts(MINIMUM_SIZE));
    assert!(!TEST_GATE.accepts(MINIMUM_SIZE.next_down()));
}

#[test]
fn size_gate_hover_uses_one_threshold_in_both_directions() {
    let mut scene = size_scene();
    for (size, expected) in [
        (JUST_ABOVE, Some(PickingInteraction::Hovered)),
        (MINIMUM_SIZE, Some(PickingInteraction::Hovered)),
        (INERT_SIZE, Some(PickingInteraction::None)),
        (JUST_ABOVE, Some(PickingInteraction::Hovered)),
        (LIVE_SIZE, Some(PickingInteraction::Hovered)),
        (JUST_ABOVE, Some(PickingInteraction::Hovered)),
        (MINIMUM_SIZE, Some(PickingInteraction::Hovered)),
        (INERT_SIZE, Some(PickingInteraction::None)),
        (MINIMUM_SIZE, Some(PickingInteraction::Hovered)),
    ] {
        set_screen_size(&mut scene, size);
        let origin = scene.local_hit + Vec3::Z;
        resolve_hover(&mut scene, origin);
        assert_eq!(hover_state(&scene, scene.widget), expected, "size {size}");
    }
}

#[test]
fn size_gate_hover_yields_to_panel_then_returns_to_widget() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    assert_eq!(
        hover_state(&scene, scene.panel),
        Some(PickingInteraction::Hovered)
    );
    set_screen_size(&mut scene, LIVE_SIZE);
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
}

#[test]
fn size_gate_slider_press_also_yields_to_owner() {
    let mut scene = size_scene();
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(
        El::new()
            .size(20.0, 10.0)
            .widget("target", Slider::new(0.0..=1.0)),
        |_| {},
    );
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("slider panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
    set_screen_size(&mut scene, INERT_SIZE);
    press(&mut scene);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
    assert!(
        scene
            .app
            .world()
            .resource::<WidgetCaptures>()
            .widget(scene.pointer)
            .is_none()
    );
}

fn slider_size_scene() -> PickingScene {
    let mut scene = size_scene();
    scene.app.add_observer(crate::slider_self_update);
    // Slider dragging reprojects through the camera's actual pointer target.
    let world = scene.app.world_mut();
    let window = world
        .query_filtered::<Entity, With<Window>>()
        .single(world)
        .expect("pointer window");
    world
        .entity_mut(scene.camera)
        .insert(RenderTarget::Window(WindowRef::Entity(window)));
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(
        El::new()
            .size(20.0, 10.0)
            .widget("target", Slider::new(0.0..=1.0).value(0.5)),
        |_| {},
    );
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("slider panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
    scene
}

fn assert_slider_points(scene: &PickingScene, expected: f32) {
    let rect = widget_record(&scene.app, scene.panel, "target").rect();
    let lens = scene
        .app
        .world()
        .get::<Camera>(scene.camera)
        .expect("camera");
    let pose = scene
        .app
        .world()
        .get::<GlobalTransform>(scene.camera)
        .expect("camera pose");
    let points = [
        (rect.x, rect.y),
        (rect.x + rect.width, rect.y),
        (rect.x, rect.y + rect.height),
    ]
    .map(|point| {
        lens.world_to_viewport(
            pose,
            super::panel_point_to_world(&scene.app, scene.panel, point),
        )
        .expect("widget projects")
    });
    let measured = points[0]
        .distance(points[1])
        .min(points[0].distance(points[2]));
    assert!(
        (measured - expected).abs() < 0.01,
        "slider measured {measured} points, expected {expected}"
    );
}

fn drag_size_slider(scene: &mut PickingScene) {
    assert_eq!(
        hover_state(scene, scene.widget),
        Some(PickingInteraction::Hovered),
        "the measured slider must receive the real pointer hit"
    );
    let before = scene
        .app
        .world()
        .get::<SliderState>(scene.widget)
        .expect("slider")
        .value();
    let mut location = pointer_location(&mut scene.app, scene.pointer);
    location.position = scene
        .app
        .world()
        .get::<Camera>(scene.camera)
        .expect("camera")
        .world_to_viewport(
            scene
                .app
                .world()
                .get::<GlobalTransform>(scene.camera)
                .expect("camera pose"),
            scene.local_hit,
        )
        .expect("slider projects");
    let pointer = scene.pointer;
    let world = scene.app.world_mut();
    for (id, mut position) in world
        .query::<(&PointerId, &mut PointerLocation)>()
        .iter_mut(world)
    {
        if *id == pointer {
            *position = PointerLocation::new(location.clone());
        }
    }
    scene.app.world_mut().write_message(PointerInput::new(
        pointer,
        location.clone(),
        PointerAction::Press(PointerButton::Primary),
    ));
    scene.app.update();
    let delta = Vec2::new(8.0, 0.0);
    location.position += delta;
    scene.app.world_mut().write_message(PointerInput::new(
        pointer,
        location.clone(),
        PointerAction::Move { delta },
    ));
    scene.app.update();
    let after = scene
        .app
        .world()
        .get::<SliderState>(scene.widget)
        .expect("dragged slider")
        .value();
    assert!(
        (after - before).abs() > 0.01,
        "real picked slider drag must change its value: {before} -> {after}"
    );
    scene.app.world_mut().write_message(PointerInput::new(
        pointer,
        location,
        PointerAction::Release(PointerButton::Primary),
    ));
    scene.app.update();
}

#[test]
fn size_gate_slider_drags_after_continuous_hover_reaches_minimum() {
    for size in [MINIMUM_SIZE, LIVE_SIZE] {
        let mut scene = slider_size_scene();
        set_screen_size(&mut scene, INERT_SIZE);
        assert_slider_points(&scene, INERT_SIZE);
        let origin = scene.local_hit + Vec3::Z;
        resolve_hover(&mut scene, origin);
        assert_ne!(
            hover_state(&scene, scene.widget),
            Some(PickingInteraction::Hovered)
        );
        // Keep the ray on the slider as it grows.
        set_screen_size(&mut scene, size);
        assert_slider_points(&scene, size);
        resolve_hover(&mut scene, origin);
        drag_size_slider(&mut scene);
    }
}

#[test]
fn size_gate_slider_at_twelve_and_a_half_points_drags_on_fresh_hover() {
    let mut scene = slider_size_scene();
    set_screen_size(&mut scene, JUST_ABOVE);
    assert_slider_points(&scene, JUST_ABOVE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    drag_size_slider(&mut scene);
}

#[test]
fn size_gate_slider_under_threshold_yields_drag_to_owner() {
    let mut scene = slider_size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    assert_slider_points(&scene, INERT_SIZE);
    let before = scene
        .app
        .world()
        .get::<SliderState>(scene.widget)
        .expect("slider")
        .value();
    press(&mut scene);
    let mut location = pointer_location(&mut scene.app, scene.pointer);
    let delta = Vec2::new(8.0, 0.0);
    location.position += delta;
    scene.app.world_mut().write_message(PointerInput::new(
        scene.pointer,
        location,
        PointerAction::Move { delta },
    ));
    scene.app.update();
    assert_eq!(
        scene
            .app
            .world()
            .get::<SliderState>(scene.widget)
            .expect("slider")
            .value(),
        before
    );
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
    assert!(
        scene
            .app
            .world()
            .resource::<WidgetCaptures>()
            .widget(scene.pointer)
            .is_none()
    );
}

#[test]
fn size_gate_default_leaves_tiny_widgets_live() {
    let mut scene = size_scene();
    scene.app.insert_resource(WidgetScreenSizeGate::default());
    set_screen_size(&mut scene, 1.0);
    dispatch_button_click(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().clicked, 1);
}

#[test]
fn size_gate_uses_projected_edges_on_a_rotated_panel() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    scene
        .app
        .world_mut()
        .entity_mut(scene.panel)
        .insert(Transform::from_rotation(
            bevy::prelude::Quat::from_rotation_z(std::f32::consts::FRAC_PI_4),
        ));
    scene.app.update();
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
    press(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().pressed, 0);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
}

#[test]
fn size_gate_measures_clipped_hit_area_not_authored_rectangle() {
    let mut scene = size_scene();
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(El::row().size(4.0, 10.0).clip(), |layout| {
        layout.with(El::new().size(20.0, 10.0).button("target"), |_| {});
    });
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("clipped panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    // Calibrate from the authored rectangle: its short side is live-sized,
    // while the narrower visible hit area must be inert.
    set_screen_size(&mut scene, LIVE_SIZE);
    let rect = match widget_record(&scene.app, scene.panel, "target").hit_area() {
        WidgetHitArea::Visible(rect) => Some(rect),
        WidgetHitArea::FullyClipped => None,
    }
    .expect("target must be partially visible");
    scene.local_hit = super::panel_point_to_world(&scene.app, scene.panel, rect.center());
    press(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().pressed, 0);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
}

#[test]
fn size_gate_diagonal_out_of_plane_tilt_yields_to_owner() {
    let mut scene = size_scene();
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(El::new().size(20.0, 20.0).button("target"), |_| {});
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("square button panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    set_screen_size(&mut scene, 100.0);
    // Each projected edge remains about 70.7 pt, but the width is under 2.5 pt.
    scene
        .app
        .world_mut()
        .entity_mut(scene.panel)
        .insert(Transform::from_rotation(
            bevy::prelude::Quat::from_axis_angle(
                Vec3::new(1.0, 1.0, 0.0).normalize(),
                89.0_f32.to_radians(),
            ),
        ));
    scene.app.update();
    let panel_normal = scene
        .app
        .world()
        .get::<GlobalTransform>(scene.panel)
        .expect("tilted panel transform")
        .rotation()
        * Vec3::Z;
    assert!(panel_normal.z.abs() < 0.02, "panel is nearly edge-on");
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
    press(&mut scene);
    assert_eq!(scene.app.world().resource::<ButtonLifecycle>().pressed, 0);
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        [scene.panel]
    );
}

#[test]
fn size_gate_each_camera_uses_its_current_projected_size() {
    let mut scene = size_scene();
    let first_camera = scene.camera;
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.camera = scene.app.world_mut().spawn(Camera::default()).id();
    let second_camera = scene.camera;
    set_screen_size(&mut scene, LIVE_SIZE);
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.camera = first_camera;
    resolve_hover(&mut scene, origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.camera = second_camera;
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.camera = first_camera;
    set_screen_size(&mut scene, JUST_ABOVE);
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.camera = second_camera;
    set_screen_size(&mut scene, JUST_ABOVE);
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
}

#[derive(Default, Resource)]
struct OwnerWheels {
    forwarded: Vec<Entity>,
    scrolled:  usize,
}

fn scrolling_scene(library_owned: bool) -> PickingScene {
    let mut scene = size_scene();
    scene.app.init_resource::<OwnerWheels>();
    scene
        .app
        .add_observer(|_: On<PanelScrolled>, mut wheels: ResMut<OwnerWheels>| {
            wheels.scrolled += 1;
        });
    let owner = scene
        .app
        .world()
        .get::<ChildOf>(scene.panel)
        .expect("owner")
        .parent();
    scene.app.world_mut().entity_mut(owner).observe(
        |scroll: On<PointerScroll>, mut wheels: ResMut<OwnerWheels>| {
            wheels.forwarded.push(scroll.original_event_target());
        },
    );
    replace_scroll_panel(&mut scene, library_owned);
    scene
}

fn replace_scroll_panel(scene: &mut PickingScene, library_owned: bool) {
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    let body = El::column().size(20.0, 10.0);
    let body = if library_owned {
        body.scroll_view("body")
    } else {
        body.id("body").scroll_y(0.0)
    };
    layout.with(body, |body| {
        body.with(El::new().size(20.0, 10.0).button("target"), |_| {});
        body.with(El::new().size(20.0, 30.0), |_| {});
    });
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("scrolling panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
}

fn assert_scroll_size_gate(library_owned: bool) {
    let mut scene = scrolling_scene(library_owned);
    set_screen_size(&mut scene, MINIMUM_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    for (size, live) in [
        (INERT_SIZE, false),
        (JUST_ABOVE, true),
        (LIVE_SIZE, true),
        (JUST_ABOVE, true),
        (INERT_SIZE, false),
        (MINIMUM_SIZE, true),
        (INERT_SIZE, false),
    ] {
        set_screen_size(&mut scene, size);
        assert_scroll_target(&mut scene, live, size);
        let origin = scene.local_hit + Vec3::Z;
        resolve_hover(&mut scene, origin);
        assert_scroll_target(&mut scene, live, size);
        *scene.app.world_mut().resource_mut::<OwnerWheels>() = OwnerWheels::default();
        let location = pointer_location(&mut scene.app, scene.pointer);
        scene.app.world_mut().write_message(PointerInput::new(
            scene.pointer,
            location,
            PointerAction::Scroll {
                unit:  MouseScrollUnit::Line,
                x:     0.0,
                y:     1.0,
                phase: TouchPhase::Moved,
            },
        ));
        scene.app.update();
        let wheels = scene.app.world().resource::<OwnerWheels>();
        assert_eq!(
            wheels.scrolled,
            usize::from(live && !library_owned),
            "size {size}"
        );
        assert_eq!(wheels.forwarded.len(), usize::from(!live), "size {size}");
        assert_scroll_target(&mut scene, live, size);
    }
    scene.app.update();
    set_screen_size(&mut scene, JUST_ABOVE);
    assert_scroll_target(&mut scene, true, JUST_ABOVE);
}

fn assert_scroll_target(scene: &mut PickingScene, live: bool, size: f32) {
    let pointer = scene.pointer;
    let target = scene
        .app
        .world_mut()
        .run_system_once(move |mut targets: HoveredScrollTargets| targets.under(pointer))
        .expect("scroll classification");
    assert_eq!(
        matches!(target, PointerScrollTarget::Scrollable { .. }),
        live,
        "size {size}"
    );
}

#[test]
fn size_gate_tiny_scroll_area_yields_wheel_to_owner() { assert_scroll_size_gate(false); }

#[test]
fn size_gate_tiny_library_scroll_view_yields_wheel_to_owner() { assert_scroll_size_gate(true); }

#[test]
fn size_gate_missing_settings_leaves_scroll_targets_usable() {
    let mut scene = scrolling_scene(false);
    scene
        .app
        .world_mut()
        .remove_resource::<WidgetScreenSizeGate>();
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    let pointer = scene.pointer;
    let target = scene
        .app
        .world_mut()
        .run_system_once(move |mut targets: HoveredScrollTargets| targets.under(pointer))
        .expect("scroll classification without gate settings");
    assert!(matches!(target, PointerScrollTarget::Scrollable { .. }));
}

#[test]
fn size_gate_widgets_on_one_panel_use_separate_sizes() {
    let mut scene = size_scene();
    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(El::column().size(20.0, 21.0), |body| {
        body.with(El::new().size(20.0, 10.0).button("target"), |_| {});
        body.with(El::new().size(20.0, 11.0).button("second"), |_| {});
    });
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("two-button panel");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    scene.widget = resolve_widget(&mut scene.app, scene.panel, "target");
    scene.local_hit = record_center_world(&scene.app, scene.panel, "target");
    let second = resolve_widget(&mut scene.app, scene.panel, "second");
    let first_origin = scene.local_hit + Vec3::Z;
    set_screen_size(&mut scene, INERT_SIZE);
    resolve_hover(&mut scene, first_origin);
    let second_origin = record_center_world(&scene.app, scene.panel, "second") + Vec3::Z;
    resolve_hover(&mut scene, second_origin);
    assert_eq!(
        hover_state(&scene, second),
        Some(PickingInteraction::Hovered)
    );
    resolve_hover(&mut scene, first_origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    resolve_hover(&mut scene, second_origin);
    assert_eq!(
        hover_state(&scene, second),
        Some(PickingInteraction::Hovered)
    );
}

#[test]
fn size_gate_setting_change_measures_inert_widgets_again() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene
        .app
        .insert_resource(WidgetScreenSizeGate::new(INERT_SIZE));
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
}

#[test]
fn size_gate_disabled_interval_admits_small_widgets() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    assert_ne!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    scene.app.insert_resource(WidgetScreenSizeGate::default());
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
    set_screen_size(&mut scene, MINIMUM_SIZE);
    scene.app.insert_resource(TEST_GATE);
    resolve_hover(&mut scene, origin);
    assert_eq!(
        hover_state(&scene, scene.widget),
        Some(PickingInteraction::Hovered)
    );
}

#[test]
fn size_gate_held_press_retains_its_owner_across_the_threshold() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, LIVE_SIZE);
    press(&mut scene);
    for size in [INERT_SIZE, MINIMUM_SIZE, LIVE_SIZE] {
        set_screen_size(&mut scene, size);
        let origin = scene.local_hit + Vec3::Z;
        resolve_hover(&mut scene, origin);
        let location = pointer_location(&mut scene.app, scene.pointer);
        scene.app.world_mut().write_message(PointerInput::new(
            scene.pointer,
            location,
            PointerAction::Move {
                delta: Vec2::X * 8.0,
            },
        ));
        scene.app.update();
        assert_eq!(
            scene
                .app
                .world()
                .resource::<WidgetCaptures>()
                .widget(scene.pointer),
            Some(scene.widget),
            "held owner at {size} points"
        );
    }
    assert_eq!(
        scene.app.world().resource::<OwnerPresses>().0,
        Vec::<Entity>::new()
    );
}

#[test]
fn size_gate_release_below_the_limit_makes_the_widget_inert_with_a_still_camera() {
    let mut scene = size_scene();
    set_screen_size(&mut scene, LIVE_SIZE);
    press(&mut scene);
    set_screen_size(&mut scene, INERT_SIZE);
    scene.app.update();
    let world = scene.app.world();
    let held = world
        .get::<WidgetSizeEligibility>(scene.widget)
        .expect("held widget");
    assert!(!held.accepts(scene.camera));
    assert!(!held.inert());
    assert_eq!(
        world.resource::<WidgetCaptures>().widget(scene.pointer),
        Some(scene.widget)
    );

    scene.app.init_resource::<EvaluatedWidgets>();
    let location = pointer_location(&mut scene.app, scene.pointer);
    scene.app.world_mut().write_message(PointerInput::new(
        scene.pointer,
        location,
        PointerAction::Release(PointerButton::Primary),
    ));
    scene.app.update();
    let world = scene.app.world_mut();
    assert_eq!(
        world.resource::<WidgetCaptures>().widget(scene.pointer),
        None
    );
    assert!(
        world
            .get::<WidgetSizeEligibility>(scene.widget)
            .expect("released widget")
            .inert()
    );
    assert_eq!(world.resource::<EvaluatedWidgets>().0, [scene.widget]);
    world.resource_mut::<EvaluatedWidgets>().0.clear();
    scene.app.update();
    assert_eq!(
        scene.app.world().resource::<EvaluatedWidgets>().0,
        Vec::<Entity>::new()
    );
}

#[test]
fn size_gate_removed_scroll_record_can_return_to_the_panel() {
    let mut scene = scrolling_scene(false);
    set_screen_size(&mut scene, INERT_SIZE);
    let origin = scene.local_hit + Vec3::Z;
    resolve_hover(&mut scene, origin);
    assert_scroll_target(&mut scene, false, INERT_SIZE);
    set_screen_size(&mut scene, MINIMUM_SIZE);

    let mut layout = LayoutBuilder::new(100.0, 50.0);
    layout.with(El::new().size(20.0, 10.0).button("target"), |_| {});
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(50.0))
        .with_tree(layout.build())
        .build()
        .expect("panel without scroll records");
    scene.app.world_mut().entity_mut(scene.panel).insert(panel);
    scene.app.update();
    scene.app.update();
    replace_scroll_panel(&mut scene, false);
    resolve_hover(&mut scene, origin);
    assert_scroll_target(&mut scene, true, MINIMUM_SIZE);
}
