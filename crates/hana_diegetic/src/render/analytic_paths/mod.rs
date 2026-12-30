//! Shared analytic quadratic path renderer.
//!
//! Text still owns shaping, font lookup, and glyph outline extraction. This
//! module owns the renderer-facing records, packing, material, shader handles,
//! and batch store so future panel-authored vector marks can use the same
//! analytic coverage path.

mod after_oit_resolve;
mod atlas;
mod batching;
mod constants;
mod geometry;
mod material;
mod packing;

pub use after_oit_resolve::PostOitResolveText3d;
use after_oit_resolve::PostOitResolveTextPlugin;
pub(super) use atlas::AtlasPatchResult;
pub(crate) use atlas::AtlasPublication;
pub(crate) use atlas::AtlasState;
pub(crate) use atlas::PathAtlas;
pub(crate) use batching::GeometryDirty;
pub(crate) use batching::MaterialDirty;
pub(crate) use batching::PathBatchKey;
pub(crate) use batching::PathBatchResources;
pub(crate) use batching::PlacementDirty;
pub(crate) use batching::TextRunBatchStore;
pub(crate) use batching::analytic_material_slot_candidate;
pub(crate) use batching::path_render_record_relative_to_first_draw_order_index;
use bevy::asset::load_internal_asset;
use bevy::pbr::MaterialPlugin;
use bevy::prelude::AlphaMode;
use bevy::prelude::App;
use bevy::prelude::Handle;
use bevy::prelude::Plugin;
use bevy::prelude::Shader;
use bevy::render::render_resource::RenderPipelineDescriptor;
use bevy::render::storage::ShaderBuffer;
pub(crate) use geometry::Bounds;
pub(crate) use geometry::ContourRole;
pub(crate) use geometry::PathContour;
pub(crate) use geometry::PathOutline;
pub(crate) use geometry::QuadraticSegment;
pub(crate) use material::PathExtendedMaterial;
pub(crate) use material::PathExtension;
pub(crate) use material::PathMaterialBuffers;
pub(crate) use material::RenderMode;
#[cfg(test)]
pub(crate) use material::path_material_oit_paint_order;
pub(crate) use material::set_path_display_table;
pub(crate) use material::set_path_material_anti_alias;
pub(crate) use material::set_path_material_atlas;
pub(crate) use material::set_path_material_hairline;
pub(crate) use material::set_path_material_record_buffers;
pub(crate) use material::set_path_material_table_buffer;
pub(crate) use packing::BandRecord;
pub(crate) use packing::CurveRecord;
pub(crate) use packing::DEFAULT_BAND_COUNT;
pub(crate) use packing::PackedPath;
pub(crate) use packing::PackedPathRecord;
pub(crate) use packing::PathQuadRecord;
pub(crate) use packing::PathRenderRecord;
pub(crate) use packing::TextFitMode;
pub(crate) use packing::build_packed_path;

use self::constants::ANALYTIC_PATH_SHADER_HANDLE;
use self::constants::ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE;
use super::AntiAlias;
use crate::constants::PLANE_DEPTH_SHADER_HANDLE;

#[inline]
pub(super) fn vertex_pull(
    render_mode: RenderMode,
    oit_paint_order: f32,
    anti_alias: AntiAlias,
    buffers: PathMaterialBuffers,
) -> PathExtension {
    material::PathExtension::vertex_pull(
        render_mode,
        AlphaMode::Blend,
        oit_paint_order,
        anti_alias,
        buffers,
    )
}

#[inline]
pub(super) fn text_vertex_pull(
    alpha_mode: AlphaMode,
    oit_paint_order: f32,
    anti_alias: AntiAlias,
    buffers: PathMaterialBuffers,
) -> PathExtension {
    let mut extension = material::PathExtension::vertex_pull(
        RenderMode::Text,
        alpha_mode,
        oit_paint_order,
        anti_alias,
        buffers,
    );
    extension.is_panel_text = true;
    extension
}

/// Stable handles for the shared analytic-path atlas buffers every run's
/// material binds.
#[derive(Clone, Debug)]
pub(crate) struct PathAtlasHandles {
    /// Shared band-packed quadratic curve records.
    pub curves:       Handle<ShaderBuffer>,
    /// Shared along-Y/along-X band records.
    pub bands:        Handle<ShaderBuffer>,
    /// Shared packed-path records, indexed by each quad record's `packed_path_index`.
    pub path_records: Handle<ShaderBuffer>,
}

pub(super) struct AnalyticPathPlugin;

/// Whether a pipeline draws analytic paths: text runs, and the panel shapes
/// that share their shaders.
///
/// Its fragment stage computes path coverage or its vertex stage pulls path
/// quads. A shadow pipeline may have no fragment stage; one with neither shader
/// keeps the standard vertex stage, which rasterizes nothing for a path batch.
#[must_use]
pub fn draws_analytic_paths(descriptor: &RenderPipelineDescriptor) -> bool {
    descriptor.vertex.shader.id() == ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE.id()
        || descriptor
            .fragment
            .as_ref()
            .is_some_and(|fragment| fragment.shader.id() == ANALYTIC_PATH_SHADER_HANDLE.id())
}

impl Plugin for AnalyticPathPlugin {
    fn build(&self, app: &mut App) {
        load_internal_asset!(
            app,
            PLANE_DEPTH_SHADER_HANDLE,
            "../../shaders/plane_depth.wesl",
            |source, _| Shader::from_wesl(source, "embedded://hana_diegetic/plane_depth.wesl")
        );
        load_internal_asset!(
            app,
            ANALYTIC_PATH_SHADER_HANDLE,
            "analytic_path.wesl",
            |source, _| Shader::from_wesl(source, "embedded://hana_diegetic/analytic_path.wesl")
        );
        load_internal_asset!(
            app,
            ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE,
            "analytic_path_vertex_pull.wesl",
            |source, _| Shader::from_wesl(
                source,
                "embedded://hana_diegetic/analytic_path_vertex_pull.wesl"
            )
        );
        app.add_plugins(MaterialPlugin::<PathExtendedMaterial>::default());
        app.add_plugins(PostOitResolveTextPlugin);
    }
}

#[cfg(test)]
mod tests {

    use bevy::prelude::AssetPlugin;
    use bevy::prelude::Assets;
    use bevy::prelude::MinimalPlugins;
    use bevy::render::Render;
    use bevy::render::RenderApp;
    use bevy::render::RenderSystems;
    use bevy::render::pipelined_rendering::PipelinedRenderingPlugin;
    use bevy::render::render_resource::CachedPipelineState;
    use bevy::render::render_resource::CachedRenderPipelineId;
    use bevy::render::render_resource::FragmentState;
    use bevy::render::render_resource::PipelineCache;
    use bevy::render::render_resource::VertexState;
    use bevy::window::ExitCondition;
    use bevy::winit::WinitPlugin;

    use super::*;

    #[test]
    fn plugin_build_holds_both_analytic_path_shaders_before_any_update() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_resource::<Assets<Shader>>();
        app.add_plugins(AnalyticPathPlugin);

        let shaders = app.world().resource::<Assets<Shader>>();
        assert!(shaders.contains(ANALYTIC_PATH_SHADER_HANDLE.id()));
        assert!(shaders.contains(ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE.id()));
    }

    #[test]
    fn first_analytic_frame_leaves_compilation_to_the_renderer_queue() -> Result<(), String> {
        use bevy::prelude::*;

        #[derive(Resource)]
        struct UncompiledPath(CachedRenderPipelineId);
        fn queue_path(mut commands: Commands, cache: Res<PipelineCache>) {
            commands.insert_resource(UncompiledPath(cache.queue_render_pipeline(
                RenderPipelineDescriptor {
                    vertex: VertexState {
                        shader: ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE,
                        ..default()
                    },
                    ..default()
                },
            )));
        }
        let mut app = App::new();
        app.add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .disable::<WinitPlugin>()
                .disable::<GilrsPlugin>()
                .disable::<PipelinedRenderingPlugin>(),
        );
        // Isolate the analytic plugin's Render work from Bevy's queue processor.
        // A first frame may enqueue paths; this plugin must perform zero compiler
        // steps itself, leaving the normal asynchronous queue to service them.
        app.sub_app_mut(RenderApp)
            .add_schedule(Schedule::new(Render));
        app.add_plugins(AnalyticPathPlugin);
        app.sub_app_mut(RenderApp)
            .configure_sets(
                Render,
                (RenderSystems::Queue, RenderSystems::Render).chain(),
            )
            .add_systems(Render, queue_path.in_set(RenderSystems::Queue));
        // PBR also registers render systems during finish. Keep the isolated
        // analytic schedule so those unrelated systems cannot enter this probe.
        let analytic_schedule = app
            .sub_app_mut(RenderApp)
            .world_mut()
            .resource_mut::<Schedules>()
            .remove(Render)
            .ok_or("analytic render schedule")?;
        app.finish();
        app.cleanup();
        app.sub_app_mut(RenderApp).add_schedule(analytic_schedule);
        app.update();
        let render = app.sub_app(RenderApp).world();
        let path = render
            .get_resource::<UncompiledPath>()
            .ok_or("first render did not queue its path")?;
        assert!(
            matches!(
                render
                    .resource::<PipelineCache>()
                    .get_render_pipeline_state(path.0),
                CachedPipelineState::Queued
            ),
            "analytic first-frame work must not synchronously process pending pipelines"
        );
        Ok(())
    }

    #[test]
    fn analytic_path_pipelines_are_found_by_either_stage() {
        let with_stages =
            |vertex: Handle<Shader>, fragment: Option<Handle<Shader>>| RenderPipelineDescriptor {
                vertex: VertexState {
                    shader: vertex,
                    ..Default::default()
                },
                fragment: fragment.map(|shader| FragmentState {
                    shader,
                    ..Default::default()
                }),
                ..Default::default()
            };
        let other = Handle::<Shader>::default();

        assert!(draws_analytic_paths(&with_stages(
            other.clone(),
            Some(ANALYTIC_PATH_SHADER_HANDLE)
        )));
        // A shadow pipeline with no fragment stage still pulls path quads.
        assert!(draws_analytic_paths(&with_stages(
            ANALYTIC_PATH_VERTEX_PULL_SHADER_HANDLE,
            None
        )));
        assert!(!draws_analytic_paths(&with_stages(
            other.clone(),
            Some(other.clone())
        )));
        assert!(!draws_analytic_paths(&with_stages(other, None)));
    }
}
