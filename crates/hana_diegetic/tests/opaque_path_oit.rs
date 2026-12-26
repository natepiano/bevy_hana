//! OIT slate panels respect the depth written by nearer analytic title ink.

use bevy::camera::Hdr;
use bevy::camera::RenderTarget;
use bevy::core_pipeline::prepass::DepthPrepass;
use bevy::prelude::*;
use bevy::render::view::NoIndirectDrawing;
use bevy::render::view::Tonemapping;
use bevy::window::WindowRef;
use hana_diegetic::AlignX;
use hana_diegetic::AlignY;
use hana_diegetic::Anchor;
use hana_diegetic::DiegeticPanel;
use hana_diegetic::El;
use hana_diegetic::GlyphShadowMode;
use hana_diegetic::LayoutBuilder;
use hana_diegetic::Mm;
use hana_diegetic::Sizing;
use hana_diegetic::StableTransparency;
use hana_diegetic::TextStyle;

mod drawn_support;

use drawn_support::CaptureRegion;
use drawn_support::CaseApp;
use drawn_support::DrawnCase;
use drawn_support::dump_pixels;
use drawn_support::run_cases;

const SIZE: u32 = 512;
/// The view of the open Frame time card that lost its title on the Mac.
const TURNED_CAMERA_POSITION: Vec3 = Vec3::new(-2.634_631_2, 14.034_615, -8.425_444);
const TURNED_CAMERA_ROTATION: Quat =
    Quat::from_xyzw(0.088_831_61, 0.910_052_3, 0.261_689_48, -0.308_921_16);
const TURNED_CAMERA_NEAR: f32 = 0.022_118_6;
const TURNED_CARD_DISTANCE: f32 = 14.0;
/// Turns of the card away from the camera, in radians.
const CARD_TURNS: [f32; 5] = [0.0, 0.3, 0.8, 1.0, 1.2];

/// Distance of a near surface that must hide the title. It is about ten depth
/// steps of the panel shaders at the card distance.
const NEAR_SURFACE_GAP: f32 = 0.001;
/// Distance between the opaque stock of a folded Hana pane and the ink of the
/// pane behind it.
const THIN_STOCK_GAP: f32 = 0.000_05;
/// Largest distance at which this picture size separates the thin stock.
const THIN_STOCK_DISTANCE: f32 = 7.0;
/// Distance of a bar that is clearly behind the title.
const BAR_BEHIND_TITLE: f32 = -0.01;
/// Bar as large as the title panel.
const CARD_BAR: Vec2 = Vec2::new(10.0, 6.0);
/// Bar that fills the picture, so its edges cannot change the picture.
const FULL_VIEW_BAR: Vec2 = Vec2::new(30.0, 20.0);

/// How the camera of the turned card orders transparent ink.
#[derive(Clone, Copy, Debug)]
enum CardView {
    Sorted,
    Stable,
    StableWithPrepass,
}

struct TitleScene {
    app:    CaseApp,
    target: Handle<Image>,
    slate:  Entity,
    region: CaptureRegion,
    camera: Entity,
}

/// A title and an opaque bar in front of the camera of the picture.
struct TurnedCard {
    app:       CaseApp,
    target:    Handle<Image>,
    region:    CaptureRegion,
    view:      Transform,
    card_view: CardView,
    /// Metres from the camera to the card.
    distance:  f32,
    title:     Entity,
    bar:       Entity,
}

fn spawn_title(app: &mut App, alpha: AlphaMode) -> Result<Entity, String> {
    spawn_title_with_width(app, alpha, 0.1)
}

fn spawn_title_with_width(
    app: &mut App,
    alpha: AlphaMode,
    world_width: f32,
) -> Result<Entity, String> {
    let mut layout = LayoutBuilder::new(100.0, 60.0);
    layout.with(
        El::new()
            .width(Sizing::GROW)
            .height(Sizing::GROW)
            .alignment(AlignX::Center, AlignY::Center),
        |builder| {
            builder.text((
                "Frame time",
                TextStyle::new(Mm(8.0))
                    .with_color(Color::WHITE)
                    .with_alpha_mode(alpha)
                    .with_shadow_mode(GlyphShadowMode::None),
            ));
        },
    );
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(60.0))
        .world_width(world_width)
        .anchor(Anchor::Center)
        .with_tree(layout.build())
        .build()
        .map_err(|error| format!("invalid title: {error}"))?;
    Ok(app
        .world_mut()
        .spawn((panel, Transform::from_xyz(0.0, 0.0, 0.001)))
        .id())
}

fn spawn_slate(app: &mut App) -> Result<Entity, String> {
    let mut layout = LayoutBuilder::new(120.0, 80.0);
    layout.with(
        El::new()
            .width(Sizing::GROW)
            .height(Sizing::GROW)
            .background(Color::srgb_u8(24, 32, 40)),
        |_| {},
    );
    let panel = DiegeticPanel::world()
        .size(Mm(120.0), Mm(80.0))
        .world_width(0.12)
        .anchor(Anchor::Center)
        .with_tree(layout.build())
        .build()
        .map_err(|error| format!("invalid slate: {error}"))?;
    Ok(app.world_mut().spawn((panel, Transform::IDENTITY)).id())
}

fn setup_title_scene(alpha: AlphaMode) -> Result<TitleScene, String> {
    let mut app = CaseApp::new();
    let region = CaptureRegion::new(UVec2::splat(SIZE), UVec2::ZERO, UVec2::splat(SIZE));
    let target = app.target(region);
    app.world_mut().spawn((
        Camera3d::default(),
        RenderTarget::Window(WindowRef::Primary),
        Hdr,
        Tonemapping::KhronosPbrNeutral,
    ));
    let mut camera = Camera::default();
    region.apply_to_camera(&mut camera);
    let camera = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            camera,
            RenderTarget::Image(target.clone().into()),
            Hdr,
            Tonemapping::KhronosPbrNeutral,
            Msaa::Off,
            StableTransparency,
            DepthPrepass,
            Transform::from_xyz(0.125, 0.10, 0.25).looking_at(Vec3::ZERO, Vec3::Y),
        ))
        .id();
    spawn_title(&mut app, alpha)?;
    let slate = spawn_slate(&mut app)?;
    app.settle()?;
    Ok(TitleScene {
        app,
        target,
        slate,
        region,
        camera,
    })
}

fn is_title_ink(pixel: [u8; 4]) -> bool { pixel[..3].iter().all(|channel| *channel > 200) }

fn check_title_ink(alpha: AlphaMode) -> Result<(), String> {
    check_title_scene_ink(alpha, setup_title_scene(alpha)?)
}

fn check_title_scene_ink(alpha: AlphaMode, scene: TitleScene) -> Result<(), String> {
    let TitleScene {
        mut app,
        target,
        slate,
        region,
        camera,
    } = scene;
    let with_slate = app.capture(target.clone())?;
    dump_pixels::<true>(
        "opaque_path_oit",
        "",
        &format!("alpha={alpha:?}"),
        region,
        region,
        &with_slate,
    )?;
    app.world_mut().entity_mut(slate).insert(Visibility::Hidden);
    // An independent reference must also expose any ink lost to its own
    // prepass. With the slate hidden, main depth is sufficient for this shot.
    app.world_mut().entity_mut(camera).remove::<DepthPrepass>();
    app.settle()?;
    let without_slate = app.capture(target)?;
    let reference = without_slate.as_chunks::<4>().0;
    let ink_pixels = reference
        .iter()
        .filter(|pixel| is_title_ink(**pixel))
        .count();
    assert!(
        ink_pixels > 100,
        "{alpha:?}: reference title has {ink_pixels} ink pixels"
    );
    let covered_ink = reference
        .iter()
        .zip(with_slate.as_chunks::<4>().0)
        .filter(|(ink, drawn)| is_title_ink(**ink) && !is_title_ink(**drawn))
        .count();
    let slate_pixels = with_slate
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[2] > 30 && pixel[0] < 50)
        .count();
    assert!(
        slate_pixels > 1000,
        "the background surface must be visible behind the title"
    );
    eprintln!("{alpha:?}: {ink_pixels} reference ink pixels, {covered_ink} covered by slate");
    assert_eq!(
        covered_ink, 0,
        "{alpha:?}: background surface covered title ink"
    );
    Ok(())
}

#[test]
fn opaque_masked_and_blended_text_draw_in_front_of_oit_slate_at_home_pose() -> Result<(), String> {
    run_cases(&[
        DrawnCase {
            name: "opaque_title_ink_survives_oit_slate",
            run:  || check_title_ink(AlphaMode::Opaque),
        },
        DrawnCase {
            name: "masked_title_ink_survives_oit_slate",
            run:  || check_title_ink(AlphaMode::Mask(0.5)),
        },
        DrawnCase {
            name: "blended_title_ink_survives_oit_slate",
            run:  || check_title_ink(AlphaMode::Blend),
        },
    ])
}

#[test]
fn blended_title_ink_draws_over_a_coplanar_opaque_mesh_without_a_prepass() -> Result<(), String> {
    let mut app = CaseApp::new();
    let region = CaptureRegion::new(UVec2::splat(1536), UVec2::ZERO, UVec2::splat(1536));
    let target = app.target(region);
    app.world_mut().spawn((
        Camera3d::default(),
        RenderTarget::Window(WindowRef::Primary),
    ));
    // This direct-drawing orthographic view exposes inverse-plane rounding against
    // the hardware depth of a coplanar mesh. No physical separation is authored.
    let camera = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            RenderTarget::Image(target.clone().into()),
            Projection::Orthographic(OrthographicProjection {
                scaling_mode: bevy::camera::ScalingMode::FixedVertical {
                    viewport_height: 0.615_308_8,
                },
                ..OrthographicProjection::default_3d()
            }),
            Tonemapping::None,
            Msaa::Off,
            StableTransparency,
            NoIndirectDrawing,
            Transform::from_xyz(0.0, 0.0, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
        ))
        .id();
    let title = spawn_title(&mut app, AlphaMode::Blend)?;
    app.world_mut()
        .entity_mut(title)
        .insert(Transform::from_xyz(0.0, 0.0, 0.0035));
    let mesh = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(Rectangle::new(0.12, 0.08));
    let material = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial {
            base_color: Color::srgb_u8(0, 0, 100),
            unlit: true,
            ..default()
        });
    let slate = app
        .world_mut()
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::from_xyz(0.0, 0.0, 0.0035),
        ))
        .id();
    app.settle()?;
    check_title_scene_ink(
        AlphaMode::Blend,
        TitleScene {
            app,
            target,
            slate,
            region,
            camera,
        },
    )
}

/// The title and an opaque bar share one plane, at the size and distance of an
/// open card. Each turn changes how the two depths round.
#[test]
fn title_ink_stays_whole_on_a_coplanar_bar_of_a_large_turned_card() -> Result<(), String> {
    run_cases(&[
        DrawnCase {
            name: "sorted_view",
            run:  || check_coplanar_bar(CardView::Sorted),
        },
        DrawnCase {
            name: "stable_view",
            run:  || check_coplanar_bar(CardView::Stable),
        },
        DrawnCase {
            name: "stable_view_with_prepass",
            run:  || check_coplanar_bar(CardView::StableWithPrepass),
        },
    ])
}

/// The depth step of the title must not bring it through a surface that is
/// really in front of it.
#[test]
fn a_near_opaque_surface_hides_the_whole_title_of_a_large_turned_card() -> Result<(), String> {
    run_cases(&[
        DrawnCase {
            name: "sorted_view_hides_title",
            run:  || check_near_surface(CardView::Sorted, NEAR_SURFACE_GAP, TURNED_CARD_DISTANCE),
        },
        DrawnCase {
            name: "stable_view_hides_title",
            run:  || check_near_surface(CardView::Stable, NEAR_SURFACE_GAP, TURNED_CARD_DISTANCE),
        },
        DrawnCase {
            name: "stable_view_thin_stock_hides_title",
            run:  || check_near_surface(CardView::Stable, THIN_STOCK_GAP, THIN_STOCK_DISTANCE),
        },
        DrawnCase {
            name: "stable_view_with_prepass_hides_title",
            run:  || {
                check_near_surface(
                    CardView::StableWithPrepass,
                    NEAR_SURFACE_GAP,
                    TURNED_CARD_DISTANCE,
                )
            },
        },
    ])
}

/// On a flat card, the bar in the plane of the title gives the same picture as a
/// bar that is clearly behind the title.
#[test]
fn a_flat_card_draws_the_same_picture_with_its_bar_in_or_behind_the_title_plane()
-> Result<(), String> {
    run_cases(&[
        DrawnCase {
            name: "sorted_view_flat_card",
            run:  || check_flat_card(CardView::Sorted),
        },
        DrawnCase {
            name: "stable_view_flat_card",
            run:  || check_flat_card(CardView::Stable),
        },
        DrawnCase {
            name: "stable_view_with_prepass_flat_card",
            run:  || check_flat_card(CardView::StableWithPrepass),
        },
    ])
}

/// Counts the title ink of the view without the bar, and the part of it that
/// the bar covers.
fn count_cut_ink(without_bar: &[u8], with_bar: &[u8]) -> (usize, usize) {
    let reference = without_bar.as_chunks::<4>().0;
    let drawn = with_bar.as_chunks::<4>().0;
    let ink_pixels = reference
        .iter()
        .filter(|pixel| is_title_ink(**pixel))
        .count();
    let bar_pixels = drawn
        .iter()
        .filter(|pixel| pixel[2] > 80 && pixel[0] < 20)
        .count();
    assert!(
        ink_pixels > 100 && bar_pixels > 1000,
        "{ink_pixels} ink pixels and {bar_pixels} bar pixels are too few"
    );
    let cut_ink = reference
        .iter()
        .zip(drawn)
        .filter(|(ink, drawn)| is_title_ink(**ink) && !is_title_ink(**drawn))
        .count();
    (ink_pixels, cut_ink)
}

impl TurnedCard {
    fn new(card_view: CardView, bar_size: Vec2, distance: f32) -> Result<Self, String> {
        let mut app = CaseApp::new();
        let region = CaptureRegion::new(UVec2::splat(SIZE), UVec2::ZERO, UVec2::splat(SIZE));
        let target = app.target(region);
        app.world_mut().spawn((
            Camera3d::default(),
            RenderTarget::Window(WindowRef::Primary),
        ));
        let view = Transform::from_translation(TURNED_CAMERA_POSITION)
            .with_rotation(TURNED_CAMERA_ROTATION.normalize());
        let mut camera = app.world_mut().spawn((
            Camera3d::default(),
            RenderTarget::Image(target.clone().into()),
            Projection::Perspective(PerspectiveProjection {
                near: TURNED_CAMERA_NEAR,
                near_clip_plane: Vec4::new(0.0, 0.0, -1.0, -TURNED_CAMERA_NEAR),
                ..default()
            }),
            Tonemapping::None,
            Msaa::Off,
            view,
        ));
        match card_view {
            CardView::Sorted => {},
            CardView::Stable => {
                camera.insert(StableTransparency);
            },
            CardView::StableWithPrepass => {
                camera.insert((StableTransparency, DepthPrepass));
            },
        }
        let title = spawn_title_with_width(&mut app, AlphaMode::Blend, 10.0)?;
        let mesh = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(Rectangle::from_size(bar_size));
        let material = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial {
                base_color: Color::srgb_u8(0, 0, 100),
                unlit: true,
                ..default()
            });
        let bar = app
            .world_mut()
            .spawn((Mesh3d(mesh), MeshMaterial3d(material)))
            .id();
        Ok(Self {
            app,
            target,
            region,
            view,
            card_view,
            distance,
            title,
            bar,
        })
    }

    /// Draws the title at one turn, with the bar `bar_gap` in front of its plane.
    fn draw_with_bar(&mut self, turn: f32, bar_gap: f32) -> Result<Vec<u8>, String> {
        let card = Transform::from_translation(
            self.view.translation + self.view.forward() * self.distance,
        )
        .with_rotation(self.view.rotation * Quat::from_rotation_y(turn));
        let bar = card.with_translation(card.translation + card.back() * bar_gap);
        self.app.world_mut().entity_mut(self.title).insert(card);
        self.app
            .world_mut()
            .entity_mut(self.bar)
            .insert((bar, Visibility::Visible));
        self.app.settle()?;
        let picture = self.app.capture(self.target.clone())?;
        dump_pixels::<true>(
            "opaque_path_oit",
            &format!("turned_card_{:?}_{turn}_{bar_gap}", self.card_view),
            "title with an opaque bar",
            self.region,
            self.region,
            &picture,
        )?;
        Ok(picture)
    }

    fn draw_without_bar(&mut self) -> Result<Vec<u8>, String> {
        self.app
            .world_mut()
            .entity_mut(self.bar)
            .insert(Visibility::Hidden);
        self.app.settle()?;
        self.app.capture(self.target.clone())
    }
}

fn check_coplanar_bar(card_view: CardView) -> Result<(), String> {
    let mut card = TurnedCard::new(card_view, CARD_BAR, TURNED_CARD_DISTANCE)?;
    let mut cut_views = Vec::new();
    for turn in CARD_TURNS {
        let with_bar = card.draw_with_bar(turn, 0.0)?;
        let without_bar = card.draw_without_bar()?;
        let (ink_pixels, cut_ink) = count_cut_ink(&without_bar, &with_bar);
        eprintln!(
            "{card_view:?}, turn {turn}: the bar covers {cut_ink} of {ink_pixels} ink pixels"
        );
        if cut_ink > 0 {
            cut_views.push(format!("turn {turn}: {cut_ink} of {ink_pixels}"));
        }
    }
    assert!(
        cut_views.is_empty(),
        "{card_view:?}: the coplanar bar covers title ink: {cut_views:?}"
    );
    Ok(())
}

fn check_near_surface(card_view: CardView, surface_gap: f32, distance: f32) -> Result<(), String> {
    let mut card = TurnedCard::new(card_view, CARD_BAR, distance)?;
    for turn in CARD_TURNS {
        let with_bar = card.draw_with_bar(turn, surface_gap)?;
        let without_bar = card.draw_without_bar()?;
        let (ink_pixels, _) = count_cut_ink(&without_bar, &with_bar);
        let visible_ink = without_bar
            .as_chunks::<4>()
            .0
            .iter()
            .zip(with_bar.as_chunks::<4>().0)
            .filter(|(ink, drawn)| is_title_ink(**ink) && drawn[0] > 0)
            .count();
        assert_eq!(
            visible_ink, 0,
            "{card_view:?}, gap {surface_gap}, turn {turn}: {visible_ink} of {ink_pixels} ink pixels show through"
        );
    }
    Ok(())
}

fn check_flat_card(card_view: CardView) -> Result<(), String> {
    let mut card = TurnedCard::new(card_view, FULL_VIEW_BAR, TURNED_CARD_DISTANCE)?;
    let bar_behind = card.draw_with_bar(0.0, BAR_BEHIND_TITLE)?;
    let bar_in_plane = card.draw_with_bar(0.0, 0.0)?;
    let ink_pixels = bar_behind
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| is_title_ink(**pixel))
        .count();
    let changed_pixels = bar_behind
        .as_chunks::<4>()
        .0
        .iter()
        .zip(bar_in_plane.as_chunks::<4>().0)
        .filter(|(behind, in_plane)| behind != in_plane)
        .count();
    assert!(
        ink_pixels > 100,
        "{card_view:?}: {ink_pixels} ink pixels are too few"
    );
    assert_eq!(
        changed_pixels, 0,
        "{card_view:?}: the plane of the bar changes a flat card"
    );
    Ok(())
}
