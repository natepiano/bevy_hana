//! Icon button layout, activation, appearance, and motion.

mod drawn_support;

use std::time::Duration;

use bevy::camera::Hdr;
use bevy::camera::NormalizedRenderTarget;
use bevy::camera::RenderTarget;
use bevy::camera::ScalingMode;
use bevy::ecs::system::RunSystemOnce;
use bevy::input::ButtonState;
use bevy::input::InputPlugin;
use bevy::input::keyboard::Key;
use bevy::input::keyboard::KeyboardInput;
use bevy::input::keyboard::NativeKey;
use bevy::picking::backend::HitData;
use bevy::picking::hover::PickingInteraction;
use bevy::picking::pointer::Location;
use bevy::picking::pointer::PointerId;
use bevy::prelude::*;
use bevy::render::view::DebandDither;
use bevy::render::view::Tonemapping;
use bevy::window::Ime;
use bevy::window::PrimaryWindow;
use bevy::window::WindowClosed;
use bevy::window::WindowFocused;
use bevy::window::WindowRef;
use drawn_support::CaptureRegion;
use drawn_support::CaseApp;
use drawn_support::DrawnCase;
use hana_diegetic::AlignX;
use hana_diegetic::AlignY;
use hana_diegetic::Anchor;
use hana_diegetic::Button;
use hana_diegetic::ButtonActivationSource;
use hana_diegetic::ButtonClicked;
use hana_diegetic::CascadeEntityCommandsExt as _;
use hana_diegetic::ComputedDiegeticPanel;
use hana_diegetic::ControlMetrics;
use hana_diegetic::DiegeticPanel;
use hana_diegetic::DiegeticTextMeasurer;
use hana_diegetic::El;
use hana_diegetic::HeadlessDiegeticUiPlugin;
use hana_diegetic::IconMark;
use hana_diegetic::LayoutBuilder;
use hana_diegetic::LayoutResult;
use hana_diegetic::Lighting;
use hana_diegetic::LucideIcon;
use hana_diegetic::Mm;
use hana_diegetic::PanelBuildError;
use hana_diegetic::PanelElementId;
use hana_diegetic::PanelWidgetReader;
use hana_diegetic::RequestWidgetFocus;
use hana_diegetic::ShadowCasting;
use hana_diegetic::Unit;
use hana_diegetic::WidgetInputPlugin;
use hana_diegetic::WidgetInteractivity;

const ID: &str = "cube";
const GLYPH: LucideIcon = LucideIcon::Box;
const PANEL_SIDE_MM: f32 = 64.0;
const LABEL_SIZE_MM: f32 = 24.0;
const FRAME_SIZE: UVec2 = UVec2::new(128, 64);
const MIN_ACCENT_BLUE_OVER_RED: u8 = 65;

#[derive(Default, Resource)]
struct Clicks(Vec<(Entity, ButtonActivationSource)>);

fn record_click(event: On<ButtonClicked>, mut clicks: ResMut<Clicks>) {
    clicks.0.push((event.entity, event.source));
}

fn icon_panel(
    mark: IconMark,
    metrics: &ControlMetrics<f32>,
    interactivity: WidgetInteractivity,
) -> Result<DiegeticPanel, PanelBuildError> {
    let mut layout = LayoutBuilder::with_root(
        El::overlay()
            .size(PANEL_SIDE_MM, PANEL_SIDE_MM)
            .alignment(AlignX::Center, AlignY::Center),
    );
    layout.with(
        Button::new()
            .choice_icon(ID, GLYPH, mark, metrics)
            .widget_interactivity(interactivity),
        |_| {},
    );
    DiegeticPanel::world()
        .size(Mm(PANEL_SIDE_MM), Mm(PANEL_SIDE_MM))
        .anchor(Anchor::Center)
        .shadow_casting(ShadowCasting::Off)
        .with_tree(layout.build())
        .build()
}

fn widget(app: &mut App, panel: Entity) -> Result<Entity, String> {
    app.world_mut()
        .run_system_once(move |reader: PanelWidgetReader| {
            reader.entity(panel, &PanelElementId::named(ID))
        })
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "The icon button has no widget entity.".to_owned())
}

struct Fixture {
    app:     App,
    window:  Entity,
    panel:   Entity,
    widget:  Entity,
    metrics: ControlMetrics<f32>,
}

impl Fixture {
    fn new(interactivity: WidgetInteractivity) -> Result<Self, String> {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, InputPlugin))
            .add_message::<Ime>()
            .add_message::<WindowClosed>()
            .add_message::<WindowFocused>()
            .insert_resource(DiegeticTextMeasurer::default())
            .init_resource::<Clicks>()
            .add_plugins((HeadlessDiegeticUiPlugin, WidgetInputPlugin))
            .add_observer(record_click);
        app.finish();

        let window = app
            .world_mut()
            .spawn(Window {
                focused: true,
                ..default()
            })
            .id();
        app.update();

        let metrics = ControlMetrics::from_label_size(LABEL_SIZE_MM);
        let panel = icon_panel(IconMark::Other, &metrics, interactivity)
            .map_err(|error| error.to_string())?;
        let panel = app.world_mut().spawn(panel).id();
        app.update();
        let widget = widget(&mut app, panel)?;
        app.world_mut()
            .trigger(RequestWidgetFocus { window, widget });
        app.update();
        Ok(Self {
            app,
            window,
            panel,
            widget,
            metrics,
        })
    }

    fn pointer_click(&mut self) {
        let widget = self.widget;
        let app = &mut self.app;
        let pointer = PointerId::Mouse;
        pointer_press(app, widget, pointer);
        app.world_mut().trigger(PointerClick {
            entity:   widget,
            pointer:  test_pointer(pointer),
            button:   PointerButton::Primary,
            hit:      test_hit(),
            duration: Duration::ZERO,
            count:    1,
        });
        pointer_release(app, widget, pointer);
        app.update();
    }

    fn keyboard_click(&mut self) {
        for state in [ButtonState::Pressed, ButtonState::Released] {
            self.app.world_mut().write_message(KeyboardInput {
                key_code: KeyCode::Space,
                logical_key: Key::Unidentified(NativeKey::Unidentified),
                state,
                text: None,
                repeat: false,
                window: self.window,
            });
            self.app.update();
        }
    }

    fn clicks(&self) -> &[(Entity, ButtonActivationSource)] {
        &self.app.world().resource::<Clicks>().0
    }
}

fn test_pointer(id: PointerId) -> Pointer {
    Pointer::new(
        id,
        Location {
            target:   NormalizedRenderTarget::None {
                width:  1,
                height: 1,
            },
            position: Vec2::ZERO,
        },
    )
}

fn test_hit() -> HitData { HitData::new(Entity::PLACEHOLDER, 0.0, None, None) }

fn pointer_press(app: &mut App, widget: Entity, pointer: PointerId) {
    app.world_mut().trigger(PointerPress {
        entity:  widget,
        pointer: test_pointer(pointer),
        button:  PointerButton::Primary,
        hit:     test_hit(),
        count:   1,
    });
    app.world_mut().flush();
}

fn pointer_release(app: &mut App, widget: Entity, pointer: PointerId) {
    app.world_mut().trigger(PointerRelease {
        entity:  widget,
        pointer: test_pointer(pointer),
        button:  PointerButton::Primary,
        hit:     test_hit(),
    });
}

#[test]
fn icon_button_is_a_row_height_square() -> Result<(), String> {
    let fixture = Fixture::new(WidgetInteractivity::Enabled)?;
    let computed = fixture
        .app
        .world()
        .get::<ComputedDiegeticPanel>(fixture.panel)
        .ok_or("The icon button panel has no computed layout.")?;
    let bounds = computed
        .layout()
        .solved()
        .and_then(LayoutResult::content_bounds)
        .ok_or("The panel has no solved icon button bounds.")?;
    let expected = fixture.metrics.row.height * Unit::Millimeters.to_points();
    assert!((bounds.width - expected).abs() <= 1e-4);
    assert!((bounds.height - expected).abs() <= 1e-4);
    Ok(())
}

#[test]
fn pointer_and_keyboard_each_click_an_icon_button_once() -> Result<(), String> {
    let mut fixture = Fixture::new(WidgetInteractivity::Enabled)?;
    fixture.pointer_click();
    fixture.keyboard_click();
    assert_eq!(
        fixture.clicks(),
        [
            (
                fixture.widget,
                ButtonActivationSource::Pointer(PointerId::Mouse)
            ),
            (fixture.widget, ButtonActivationSource::Semantic),
        ]
    );
    Ok(())
}

#[test]
fn disabled_icon_button_ignores_pointer_and_keyboard() -> Result<(), String> {
    let mut fixture = Fixture::new(WidgetInteractivity::Disabled)?;
    fixture.pointer_click();
    fixture.keyboard_click();
    assert_eq!(fixture.clicks(), []);
    Ok(())
}

fn spawn_capture_camera(app: &mut App, target: Handle<Image>, region: CaptureRegion) {
    app.world_mut().spawn((Window::default(), PrimaryWindow));
    app.world_mut().spawn((
        Camera3d::default(),
        RenderTarget::Window(WindowRef::Primary),
        Hdr,
        Tonemapping::KhronosPbrNeutral,
        DebandDither::Disabled,
    ));
    let mut camera = Camera::default();
    region.apply_to_camera(&mut camera);
    app.world_mut().spawn((
        Camera3d::default(),
        camera,
        Projection::Orthographic(OrthographicProjection {
            scaling_mode: ScalingMode::FixedVertical {
                viewport_height: f32::from(Mm(PANEL_SIDE_MM)),
            },
            ..OrthographicProjection::default_3d()
        }),
        RenderTarget::Image(target.into()),
        Hdr,
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
        Transform::from_xyz(0.0, 0.0, 1.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
}

fn spawn_capture_button(
    app: &mut App,
    mark: IconMark,
    metrics: &ControlMetrics<f32>,
    centre: f32,
) -> Result<Entity, String> {
    let panel = icon_panel(mark, metrics, WidgetInteractivity::Enabled)
        .map_err(|error| error.to_string())?;
    let x = f32::from(Mm(PANEL_SIDE_MM)) * centre;
    let panel = app
        .world_mut()
        .spawn((panel, Transform::from_xyz(x, 0.0, 0.0)))
        .id();
    app.world_mut()
        .commands()
        .entity(panel)
        .override_lighting(Lighting::Unlit);
    Ok(panel)
}

fn check_accent(
    app: &mut CaseApp,
    target: Handle<Image>,
    region: CaptureRegion,
    state: &str,
) -> Result<(), String> {
    let pixels = app.capture(target)?;
    drawn_support::dump_pixels::<false>(
        "icon_button",
        state,
        "Current button on the left. Unmarked button on the right.",
        region,
        region,
        &pixels,
    )?;
    let slot_pixels = usize::try_from(FRAME_SIZE.y).map_err(|error| error.to_string())?;
    let width = slot_pixels * 2;
    let mut glyph = [false; 2];
    let mut bar = [false; 2];
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel[2].saturating_sub(pixel[0]) <= MIN_ACCENT_BLUE_OVER_RED {
            continue;
        }
        let slot = (index % width) / slot_pixels;
        let row = index / width;
        if row < slot_pixels * 3 / 4 {
            glyph[slot] = true;
        } else {
            bar[slot] = true;
        }
    }
    assert_eq!(glyph, [true, false], "Accent glyph in {state}");
    assert_eq!(bar, [true, false], "Accent bar in {state}");
    Ok(())
}

fn current_accent_case() -> Result<(), String> {
    let mut app = CaseApp::new();
    let region = CaptureRegion::new(FRAME_SIZE, UVec2::ZERO, FRAME_SIZE);
    let target = app.target(region);
    spawn_capture_camera(&mut app, target.clone(), region);
    let metrics = ControlMetrics::from_label_size(LABEL_SIZE_MM);
    let current_panel = spawn_capture_button(&mut app, IconMark::Current, &metrics, -0.5)?;
    let other_panel = spawn_capture_button(&mut app, IconMark::Other, &metrics, 0.5)?;
    app.settle()?;
    let current = widget(&mut app, current_panel)?;
    let other = widget(&mut app, other_panel)?;

    check_accent(&mut app, target.clone(), region, "rest")?;
    for entity in [current, other] {
        app.world_mut()
            .entity_mut(entity)
            .insert(PickingInteraction::Hovered);
    }
    app.update();
    check_accent(&mut app, target.clone(), region, "hover")?;

    pointer_press(&mut app, current, PointerId::Mouse);
    pointer_press(&mut app, other, PointerId::Touch(1));
    app.update();
    check_accent(&mut app, target, region, "press")
}

#[test]
fn current_icon_button_keeps_the_accent_glyph_and_bar() -> Result<(), String> {
    drawn_support::run_cases(&[DrawnCase {
        name: "current_icon_button_keeps_the_accent_glyph_and_bar",
        run:  current_accent_case,
    }])
}

fn glyph_top(app: &mut CaseApp, target: &Handle<Image>, width: usize) -> Result<usize, String> {
    app.capture(target.clone())?
        .as_chunks::<4>()
        .0
        .iter()
        .position(|pixel| pixel[2].saturating_sub(pixel[0]) > MIN_ACCENT_BLUE_OVER_RED)
        .map(|index| index / width)
        .ok_or_else(|| "The rendered icon button has no accent glyph pixels.".to_owned())
}

fn glyph_motion_case() -> Result<(), String> {
    let mut app = CaseApp::new();
    let frame = UVec2::splat(FRAME_SIZE.y);
    let region = CaptureRegion::new(frame, UVec2::ZERO, frame);
    let width = usize::try_from(frame.x).map_err(|error| error.to_string())?;
    let target = app.target(region);
    spawn_capture_camera(&mut app, target.clone(), region);
    let metrics = ControlMetrics::from_label_size(LABEL_SIZE_MM);
    let panel = spawn_capture_button(&mut app, IconMark::Current, &metrics, 0.0)?;
    app.settle()?;
    let entity = widget(&mut app, panel)?;
    let rest = glyph_top(&mut app, &target, width)?;

    app.world_mut()
        .entity_mut(entity)
        .insert(PickingInteraction::Hovered);
    app.update();
    let hovered = glyph_top(&mut app, &target, width)?;
    assert!(hovered < rest, "Hover must raise the glyph.");

    pointer_press(&mut app, entity, PointerId::Mouse);
    app.update();
    let pressed = glyph_top(&mut app, &target, width)?;
    assert!(pressed > rest, "Press must lower the glyph.");

    app.world_mut()
        .entity_mut(entity)
        .remove::<PickingInteraction>();
    pointer_release(&mut app, entity, PointerId::Mouse);
    app.update();
    let released = glyph_top(&mut app, &target, width)?;
    assert_eq!(
        released, rest,
        "Release outside must restore the rest position."
    );
    Ok(())
}

#[test]
fn icon_button_glyph_moves_with_pointer_state() -> Result<(), String> {
    drawn_support::run_cases(&[DrawnCase {
        name: "icon_button_glyph_moves_with_pointer_state",
        run:  glyph_motion_case,
    }])
}
