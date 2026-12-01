//! Checks when native fold playback emits the last stage event.

use std::error::Error;
use std::f32::consts::FRAC_PI_2;
use std::time::Duration;

use bevy::app::App;
use bevy::app::TaskPoolPlugin;
use bevy::asset::AssetPlugin;
use bevy::curve::EaseFunction;
use bevy::ecs::system::RunSystemOnce as _;
use bevy::math::Vec3;
use bevy::prelude::Entity;
use bevy::prelude::On;
use bevy::prelude::ResMut;
use bevy::prelude::Resource;
use bevy::time::Time;
use bevy::time::Virtual;
use hana_valence::AnchorFrame;
use hana_valence::AnchorSite;
use hana_valence::Angle;
use hana_valence::Displacement;
use hana_valence::Edge;
use hana_valence::FoldCommands;
use hana_valence::FoldPlugin;
use hana_valence::FoldSequenceBuilder;
use hana_valence::FoldStageEnd;
use hana_valence::FoldTiming;
use hana_valence::Hinge;
use hana_valence::Orientation;
use hana_valence::Position;
use hana_valence::ResolvedAnchorGeometry;
use hana_valence::SequenceCommand;
use hana_valence::SequenceDirection;
use hana_valence::SequenceOwner;

const STEP: Duration = Duration::from_millis(125);
const END_UPDATE: u32 = 6;

#[derive(Default, Resource)]
struct StageEnds {
    update: u32,
    events: Vec<(SequenceDirection, u32)>,
}

#[test]
fn the_stage_ends_on_update_six_in_both_directions() -> Result<(), Box<dyn Error>> {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        AssetPlugin::default(),
        FoldPlugin,
    ))
    .insert_resource(Time::<Virtual>::default())
    .init_resource::<StageEnds>()
    .add_observer(
        |event: On<FoldStageEnd>, mut stage_ends: ResMut<StageEnds>| {
            let update = stage_ends.update;
            stage_ends.events.push((event.direction, update));
        },
    );
    let sequence = spawn_fold(&mut app)?;
    app.update();

    for command in [SequenceCommand::Play, SequenceCommand::PlayBackward] {
        app.world_mut()
            .run_system_once(move |mut commands: FoldCommands| {
                commands.apply(sequence, SequenceOwner::NativePlayback, command);
            })
            .map_err(|error| error.to_string())?;
        for update in 1..=END_UPDATE + 1 {
            app.world_mut().resource_mut::<StageEnds>().update = update;
            app.world_mut()
                .resource_mut::<Time<Virtual>>()
                .advance_by(STEP);
            app.update();
        }
    }

    assert_eq!(
        app.world().resource::<StageEnds>().events.as_slice(),
        [
            (SequenceDirection::Forward, END_UPDATE),
            (SequenceDirection::Backward, END_UPDATE),
        ],
    );
    Ok(())
}

fn spawn_fold(app: &mut App) -> Result<Entity, Box<dyn Error>> {
    let edge = Edge {
        start: AnchorSite::Vertex(0),
        end:   AnchorSite::Vertex(1),
    };
    let start = AnchorFrame::try_new(Position::from(Vec3::NEG_Y), Orientation::default())?;
    let end = AnchorFrame::try_new(Position::from(Vec3::Y), Orientation::default())?;
    let geometry = ResolvedAnchorGeometry::try_new([(edge.start, start), (edge.end, end)], [edge])?;
    let hinge = Hinge::try_new(
        edge,
        Angle::default(),
        Angle::from_radians(FRAC_PI_2)?,
        Displacement::default(),
    )?;
    let member = app.world_mut().spawn((geometry, hinge)).id();
    let timing = FoldTiming::new(STEP * END_UPDATE, EaseFunction::Linear);
    let fold = FoldSequenceBuilder::new(timing).stage(member).build();
    Ok(app.world_mut().spawn(fold).id())
}
