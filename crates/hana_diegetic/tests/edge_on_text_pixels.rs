//! World panel text fades out as its face turns edge-on to the camera.

mod drawn_support;

use bevy::camera::Hdr;
use bevy::camera::RenderTarget;
use bevy::camera::ScalingMode;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::tonemapping::DebandDither;
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::prelude::*;
use bevy::window::WindowRef;
use drawn_support::CaptureRegion;
use drawn_support::CaseApp;
use drawn_support::DrawnCase;
use hana_diegetic::Anchor;
use hana_diegetic::CascadeEntityCommandsExt as _;
use hana_diegetic::DiegeticPanel;
use hana_diegetic::El;
use hana_diegetic::GlyphShadowMode;
use hana_diegetic::LayoutBuilder;
use hana_diegetic::Lighting;
use hana_diegetic::Mm;
use hana_diegetic::StableTransparency;
use hana_diegetic::Text;
use hana_diegetic::TextStyle;

const SIZE: UVec2 = UVec2::new(240, 160);
const SURFACE: Color = Color::srgba(0.12, 0.18, 0.24, 1.0);
/// Below the shader's zero-ink angle.
const EDGE_ON_DEGREES: f32 = 2.0;
/// Halfway through the shader's fade, in angle.
const MID_FADE_DEGREES: f32 = 5.5;
/// Above the shader's full-ink angle, still steeply tilted.
const READABLE_DEGREES: f32 = 20.0;
const FACE_ON_DEGREES: f32 = 90.0;
/// One sRGB step of noise between two captures of one scene.
const CHANNEL_TOLERANCE: u8 = 1;

#[derive(Clone, Copy)]
enum Ink {
    Drawn,
    Absent,
}

impl Ink {
    const fn layer(self) -> usize {
        match self {
            Self::Drawn => 0,
            Self::Absent => 1,
        }
    }
}

/// The ink and no-ink captures of one view angle.
struct AnglePair {
    drawn:  Vec<u8>,
    absent: Vec<u8>,
}

impl AnglePair {
    /// Pixels where the ink capture differs from the no-ink capture.
    fn ink_pixels(&self) -> usize {
        pixel_pairs(&self.drawn, &self.absent)
            .filter(|(drawn, absent)| {
                drawn[..3]
                    .iter()
                    .zip(&absent[..3])
                    .any(|(drawn, absent)| drawn.abs_diff(*absent) > CHANNEL_TOLERANCE)
            })
            .count()
    }

    /// Largest linear-light gain the ink adds to one channel of one pixel.
    fn peak_ink(&self) -> f32 {
        pixel_pairs(&self.drawn, &self.absent)
            .flat_map(|(drawn, absent)| {
                drawn[..3]
                    .iter()
                    .zip(&absent[..3])
                    .map(|(drawn, absent)| linear(*drawn) - linear(*absent))
            })
            .fold(0.0, f32::max)
    }
}

fn pixel_pairs<'a>(
    drawn: &'a [u8],
    absent: &'a [u8],
) -> impl Iterator<Item = (&'a [u8; 4], &'a [u8; 4])> {
    drawn
        .as_chunks::<4>()
        .0
        .iter()
        .zip(absent.as_chunks::<4>().0)
}

fn linear(channel: u8) -> f32 { Color::srgb_u8(channel, 0, 0).to_linear().red }

fn camera(app: &mut CaseApp) -> (Entity, Handle<Image>) {
    app.world_mut().spawn((
        Camera3d::default(),
        RenderTarget::Window(WindowRef::Primary),
        Hdr,
        Tonemapping::None,
        RenderLayers::none(),
    ));
    let region = CaptureRegion::new(SIZE, UVec2::ZERO, SIZE);
    let target = app.target(region);
    let mut capture = Camera::default();
    region.apply_to_camera(&mut capture);
    let entity = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            capture,
            RenderTarget::Image(target.clone().into()),
            Hdr,
            Tonemapping::None,
            DebandDither::Disabled,
            Msaa::Off,
            StableTransparency,
            Projection::Orthographic(OrthographicProjection {
                scaling_mode: ScalingMode::FixedVertical {
                    viewport_height: 0.080,
                },
                ..OrthographicProjection::default_3d()
            }),
            Transform::from_xyz(0.0, 0.0, 0.25).looking_at(Vec3::ZERO, Vec3::Y),
            RenderLayers::layer(Ink::Drawn.layer()),
        ))
        .id();
    (entity, target)
}

fn panel(app: &mut CaseApp, ink: Ink) -> Result<Entity, String> {
    let mut builder = LayoutBuilder::with_root(El::new().size(100.0, 60.0).background(SURFACE));
    let color = match ink {
        Ink::Drawn => Color::WHITE,
        Ink::Absent => Color::NONE,
    };
    builder.text(Text::new(
        "HI",
        TextStyle::new(Mm(40.0))
            .with_color(color)
            .with_shadow_mode(GlyphShadowMode::None),
    ));
    let panel = DiegeticPanel::world()
        .size(Mm(100.0), Mm(60.0))
        .anchor(Anchor::Center)
        .with_tree(builder.build())
        .build()
        .map_err(|error| format!("panel: {error}"))?;
    let entity = app
        .world_mut()
        .spawn((
            panel,
            Transform::default(),
            RenderLayers::layer(ink.layer()),
        ))
        .id();
    app.world_mut()
        .commands()
        .entity(entity)
        .override_lighting(Lighting::Unlit);
    Ok(entity)
}

/// The panel tilts about its horizontal axis until its face meets the view
/// direction at `degrees`.
fn capture_angle(
    app: &mut CaseApp,
    camera: Entity,
    target: &Handle<Image>,
    panels: [Entity; 2],
    degrees: f32,
) -> Result<AnglePair, String> {
    let tilt = Quat::from_rotation_x((90.0 - degrees).to_radians());
    for panel in panels {
        app.world_mut()
            .entity_mut(panel)
            .insert(Transform::from_rotation(tilt));
    }
    let mut capture = |ink: Ink| -> Result<Vec<u8>, String> {
        app.world_mut()
            .entity_mut(camera)
            .insert(RenderLayers::layer(ink.layer()));
        app.settle()?;
        app.capture(target.clone())
    };
    let drawn = capture(Ink::Drawn)?;
    let absent = capture(Ink::Absent)?;
    let region = CaptureRegion::new(SIZE, UVec2::ZERO, SIZE);
    drawn_support::dump_pixels::<false>(
        "edge_on_text_pixels",
        "",
        &format!("degrees={degrees}"),
        region,
        region,
        &drawn,
    )?;
    Ok(AnglePair { drawn, absent })
}

fn text_fades_to_nothing_edge_on() -> Result<(), String> {
    let mut app = CaseApp::new();
    let (camera, target) = camera(&mut app);
    let panels = [panel(&mut app, Ink::Drawn)?, panel(&mut app, Ink::Absent)?];

    let face_on = capture_angle(&mut app, camera, &target, panels, FACE_ON_DEGREES)?;
    let readable = capture_angle(&mut app, camera, &target, panels, READABLE_DEGREES)?;
    let mid_fade = capture_angle(&mut app, camera, &target, panels, MID_FADE_DEGREES)?;
    let edge_on = capture_angle(&mut app, camera, &target, panels, EDGE_ON_DEGREES)?;

    let face_on_peak = face_on.peak_ink();
    let readable_peak = readable.peak_ink();
    let mid_fade_peak = mid_fade.peak_ink();
    eprintln!(
        "peak ink: face-on {face_on_peak:.3}, {READABLE_DEGREES} deg {readable_peak:.3}, \
         {MID_FADE_DEGREES} deg {mid_fade_peak:.3}; edge-on ink pixels {}",
        edge_on.ink_pixels(),
    );
    assert!(face_on.ink_pixels() > 200, "face-on text missing");
    assert!(
        readable_peak > 0.9 * face_on_peak,
        "readable text faded: {readable_peak:.3} of face-on {face_on_peak:.3}",
    );
    let mid_ratio = mid_fade_peak / readable_peak;
    assert!(
        (0.25..=0.75).contains(&mid_ratio),
        "mid-fade text is not partial: {mid_ratio:.3} of full",
    );
    assert_eq!(edge_on.ink_pixels(), 0, "edge-on text drew ink");
    Ok(())
}

#[test]
fn world_text_fades_as_its_face_turns_edge_on() -> Result<(), String> {
    drawn_support::run_cases(&[DrawnCase {
        name: "edge_on_fade",
        run:  text_fades_to_nothing_edge_on,
    }])
}
