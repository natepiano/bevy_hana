use std::collections::HashMap;
use std::sync::Arc;

use bevy::app::SubApp;
use bevy::asset::UntypedAssetId;
use bevy::camera::visibility::ViewVisibility;
use bevy::core_pipeline::core_3d::AlphaMask3d;
use bevy::core_pipeline::core_3d::Opaque3d;
use bevy::core_pipeline::core_3d::Transparent3d;
use bevy::core_pipeline::deferred::AlphaMask3dDeferred;
use bevy::core_pipeline::deferred::Opaque3dDeferred;
use bevy::core_pipeline::oit::resolve::OitResolveBindGroup;
use bevy::core_pipeline::oit::resolve::OitResolvePipelineId;
use bevy::core_pipeline::prepass::AlphaMask3dPrepass;
use bevy::core_pipeline::prepass::Opaque3dPrepass;
use bevy::ecs::entity::EntityHashMap;
use bevy::ecs::system::ReadOnlySystemParam;
use bevy::ecs::system::SystemParam;
use bevy::ecs::system::lifetimeless::SRes;
use bevy::extract::sync_world::MainEntity;
use bevy::extract::sync_world::MainEntityHashSet;
use bevy::material::labels::DrawFunctionLabel;
use bevy::material::labels::InternedDrawFunctionLabel;
use bevy::pbr::DeferredAlphaMaskDrawFunction;
use bevy::pbr::DeferredOpaqueDrawFunction;
use bevy::pbr::DrawDepthOnlyPrepass;
use bevy::pbr::DrawMaterial;
use bevy::pbr::DrawPrepass;
use bevy::pbr::LightEntity;
use bevy::pbr::MainPassAlphaMaskDrawFunction;
use bevy::pbr::MainPassOpaqueDrawFunction;
use bevy::pbr::MainPassTransmissiveDrawFunction;
use bevy::pbr::MainPassTransparentDrawFunction;
use bevy::pbr::MeshMaterial3d;
use bevy::pbr::PreparedMaterial;
use bevy::pbr::PrepassAlphaMaskDrawFunction;
use bevy::pbr::PrepassOpaqueDepthOnlyDrawFunction;
use bevy::pbr::PrepassOpaqueDrawFunction;
use bevy::pbr::Shadow;
use bevy::pbr::ShadowsDepthOnlyDrawFunction;
use bevy::pbr::ShadowsDrawFunction;
use bevy::pbr::SpecializedMaterialPipelineCache;
use bevy::pbr::Transmissive3d;
use bevy::pbr::ViewLightEntities;
use bevy::prelude::AssetServer;
use bevy::prelude::Component;
use bevy::prelude::Entity;
use bevy::prelude::Handle;
use bevy::prelude::Local;
use bevy::prelude::Mesh3d;
use bevy::prelude::Query;
use bevy::prelude::Res;
use bevy::prelude::ResMut;
use bevy::prelude::Resource;
use bevy::render::Extract;
use bevy::render::erased_render_asset::ErasedRenderAssets;
use bevy::render::render_phase::AddRenderCommand;
use bevy::render::render_phase::DrawFunctionId;
use bevy::render::render_phase::DrawFunctions;
use bevy::render::render_phase::PhaseItem;
use bevy::render::render_phase::RenderCommand;
use bevy::render::render_phase::RenderCommandResult;
use bevy::render::render_phase::TrackedRenderPass;
use bevy::render::render_resource::CachedRenderPipelineId;
use bevy::render::render_resource::PipelineCache;
use bevy::render::view::ExtractedView;
use bevy::render::view::RenderVisibleEntities;
use bevy::shader::Shader;

use super::PathExtendedMaterial;
use super::SdfExtendedMaterial;
use super::analytic_paths::PostOitResolveText3d;

/// Connects a render batch to its tooltip so its parts can draw together.
#[derive(Component)]
pub(super) struct TooltipBatch {
    pub(super) panel: Entity,
    pub(super) part:  TooltipBatchPart,
}

/// The part of a tooltip that a batch draws.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum TooltipBatchPart {
    Body,
    Shadow,
    Text,
}

#[derive(Resource)]
pub(super) struct TooltipOitResolveShader(pub(super) Handle<Shader>);

impl TooltipOitResolveShader {
    pub(super) const PATH: &str = "embedded://bevy_core_pipeline/oit/resolve/oit_resolve.wesl";
}

/// Extracted body, shadow, and text batches grouped by tooltip.
#[derive(Default, Resource)]
pub(super) struct VisibleTooltipBatches(EntityHashMap<Vec<(MainEntity, TooltipBatchPart)>>);

/// Batches to skip in each camera view and its light views.
#[derive(Default, Resource)]
pub(super) struct HeldTooltipBatches(EntityHashMap<MainEntityHashSet>);

pub(super) fn extract_visible_tooltip_batches(
    batches: Extract<
        Query<(
            Entity,
            &ViewVisibility,
            &TooltipBatch,
            Option<&MeshMaterial3d<SdfExtendedMaterial>>,
            Option<&MeshMaterial3d<PathExtendedMaterial>>,
        )>,
    >,
    mut materials: ResMut<TooltipMaterials>,
    mut visible: ResMut<VisibleTooltipBatches>,
) {
    visible.0.retain(|_, batches| {
        let populated = !batches.is_empty();
        batches.clear();
        populated
    });
    materials.0.clear();
    for (entity, visibility, tooltip, sdf, text) in &batches {
        // Hidden batches can enter light views before a camera sees them.
        if let Some(id) = sdf
            .map(|m| m.0.id().untyped())
            .or_else(|| text.map(|m| m.0.id().untyped()))
        {
            materials.0.push(id);
        }
        if visibility.get() {
            visible
                .0
                .entry(tooltip.panel)
                .or_default()
                .push((entity.into(), tooltip.part));
        }
    }
}

/// Reports whether a view can draw the tooltip and resolve its shadow.
#[derive(SystemParam)]
pub(super) struct TooltipPipelineReadiness<'w> {
    cache:          Res<'w, PipelineCache>,
    asset_server:   Res<'w, AssetServer>,
    resolve_shader: Option<Res<'w, TooltipOitResolveShader>>,
    resolve_group:  Option<Res<'w, OitResolveBindGroup>>,
}

impl TooltipPipelineReadiness<'_> {
    fn pipeline_is_ready(&self, pipeline: CachedRenderPipelineId) -> bool {
        self.cache.get_render_pipeline(pipeline).is_some()
    }

    fn resolve_is_ready(&self, resolve: OitResolvePipelineId) -> bool {
        self.resolve_group.is_some()
            && self
                .resolve_shader
                .as_ref()
                .is_none_or(|shader| self.asset_server.is_loaded(shader.0.id()))
            && self.pipeline_is_ready(resolve.0)
    }
}

pub(super) fn hold_unready_tooltips(
    batches: Res<VisibleTooltipBatches>,
    views: Query<(
        Entity,
        &ExtractedView,
        &RenderVisibleEntities,
        Option<&OitResolvePipelineId>,
        Option<&ViewLightEntities>,
    )>,
    light_views: Query<(Entity, &LightEntity)>,
    material_pipelines: Res<SpecializedMaterialPipelineCache>,
    readiness: TooltipPipelineReadiness,
    mut held: ResMut<HeldTooltipBatches>,
    mut visible_batches: Local<Vec<(MainEntity, TooltipBatchPart)>>,
    mut shared_shadow_holds: Local<MainEntityHashSet>,
) {
    // HeldTooltipBatches drops its sets here. Each held view allocates a new set each frame.
    held.0.clear();
    if batches.0.is_empty() {
        return;
    }
    shared_shadow_holds.clear();
    for (view_entity, view, visible, resolve, lights) in &views {
        let Some(meshes) = visible.get::<Mesh3d>() else {
            continue;
        };
        let pipelines = material_pipelines.get(&view.retained_view_entity);
        for batches in batches.0.values() {
            visible_batches.clear();
            visible_batches.extend(batches.iter().copied().filter(|(entity, _)| {
                meshes.entities_gpu_culling.contains_key(entity)
                    || meshes
                        .entities_cpu_culling
                        .binary_search_by_key(entity, |(_, visible)| *visible)
                        .is_ok()
            }));
            if visible_batches.is_empty() {
                continue;
            }
            let has_body = visible_batches
                .iter()
                .any(|(_, part)| *part == TooltipBatchPart::Body);
            let ready = has_body
                && visible_batches.iter().all(|(entity, part)| {
                    pipelines
                        .and_then(|pipelines| pipelines.get(entity))
                        .is_some_and(|&pipeline| readiness.pipeline_is_ready(pipeline))
                        && (*part != TooltipBatchPart::Shadow
                            || resolve
                                .copied()
                                .is_none_or(|resolve| readiness.resolve_is_ready(resolve)))
                });
            if !ready {
                held.0
                    .entry(view_entity)
                    .or_default()
                    .extend(visible_batches.iter().map(|&(entity, _)| entity));
                let casters = || batches.iter().map(|&(entity, _)| entity);
                if let Some(lights) = lights {
                    for &light in &lights.lights {
                        held.0.entry(light).or_default().extend(casters());
                    }
                }
                shared_shadow_holds.extend(casters());
            }
        }
    }
    if !shared_shadow_holds.is_empty() {
        // Point and spot lights share shadow maps across cameras.
        for (light, kind) in &light_views {
            if !matches!(kind, LightEntity::Directional { .. }) {
                held.0
                    .entry(light)
                    .or_default()
                    .extend(shared_shadow_holds.iter().copied());
            }
        }
    }
}

/// Only tooltip materials use this command before the standard Bevy draw commands.
pub(super) struct CheckTooltipHold;

impl<P: PhaseItem> RenderCommand<P> for CheckTooltipHold {
    type Param = SRes<HeldTooltipBatches>;
    type ViewQuery = Entity;
    type ItemQuery = ();

    fn render<'w>(
        item: &P,
        view: Entity,
        _: Option<()>,
        held: Res<'w, HeldTooltipBatches>,
        _: &mut TrackedRenderPass<'w>,
    ) -> RenderCommandResult {
        if held
            .0
            .get(&view)
            .is_some_and(|entities| entities.contains(&item.main_entity()))
        {
            RenderCommandResult::Skip
        } else {
            RenderCommandResult::Success
        }
    }
}

/// Each tooltip batch owns a separate SDF or text material.
#[derive(Resource, Default)]
pub(super) struct TooltipMaterials(pub(super) Vec<UntypedAssetId>);

/// Maps Bevy material labels to the corresponding tooltip commands.
#[derive(Resource)]
pub(super) struct TooltipDraws(pub(super) HashMap<InternedDrawFunctionLabel, DrawFunctionId>);

impl TooltipDraws {
    pub(super) fn register(render: &mut SubApp) -> Self {
        let mut draws = Self(HashMap::new());
        draws.add::<Opaque3d, DrawMaterial>(render, MainPassOpaqueDrawFunction);
        draws.add::<AlphaMask3d, DrawMaterial>(render, MainPassAlphaMaskDrawFunction);
        draws.add::<Transmissive3d, DrawMaterial>(render, MainPassTransmissiveDrawFunction);
        draws.add::<Transparent3d, DrawMaterial>(render, MainPassTransparentDrawFunction);
        draws.add::<Opaque3dPrepass, DrawPrepass>(render, PrepassOpaqueDrawFunction);
        draws.add::<Opaque3dPrepass, DrawDepthOnlyPrepass>(
            render,
            PrepassOpaqueDepthOnlyDrawFunction,
        );
        draws.add::<AlphaMask3dPrepass, DrawPrepass>(render, PrepassAlphaMaskDrawFunction);
        draws.add::<Opaque3dDeferred, DrawPrepass>(render, DeferredOpaqueDrawFunction);
        draws.add::<AlphaMask3dDeferred, DrawPrepass>(render, DeferredAlphaMaskDrawFunction);
        draws.add::<Shadow, DrawPrepass>(render, ShadowsDrawFunction);
        draws.add::<Shadow, DrawDepthOnlyPrepass>(render, ShadowsDepthOnlyDrawFunction);
        if render
            .world()
            .contains_resource::<DrawFunctions<PostOitResolveText3d>>()
            && let Some(&transparent) = draws.0.get(&MainPassTransparentDrawFunction.intern())
        {
            let post = register_tooltip_draw::<PostOitResolveText3d, DrawMaterial>(render);
            render.insert_resource(TooltipPostResolve { transparent, post });
        }
        draws
    }

    fn add<P, C>(&mut self, render: &mut SubApp, label: impl DrawFunctionLabel)
    where
        P: PhaseItem,
        C: RenderCommand<P> + Send + Sync + 'static,
        C::Param: ReadOnlySystemParam,
    {
        if render.world().contains_resource::<DrawFunctions<P>>() {
            self.0
                .insert(label.intern(), register_tooltip_draw::<P, C>(render));
        }
    }
}

fn register_tooltip_draw<P, C>(render: &mut SubApp) -> DrawFunctionId
where
    P: PhaseItem,
    C: RenderCommand<P> + Send + Sync + 'static,
    C::Param: ReadOnlySystemParam,
{
    render.add_render_command::<P, (CheckTooltipHold, C)>();
    render
        .world()
        .resource::<DrawFunctions<P>>()
        .read()
        .id::<(CheckTooltipHold, C)>()
}

pub(super) fn route_tooltip_materials(
    batches: Res<TooltipMaterials>,
    draws: Res<TooltipDraws>,
    mut materials: ResMut<ErasedRenderAssets<PreparedMaterial>>,
) -> bevy::ecs::error::Result {
    for &id in &batches.0 {
        let Some(material) = materials.get_mut(id) else {
            continue;
        };
        if material
            .properties
            .get_draw_function(MainPassTransparentDrawFunction)
            == draws
                .0
                .get(&MainPassTransparentDrawFunction.intern())
                .copied()
        {
            continue;
        }
        // Bevy creates a new Arc for each preparation. Specialization later copies the Arc.
        let properties = Arc::get_mut(&mut material.properties)
            .ok_or_else(|| format!("Bevy shared tooltip material {id:?} before specialization"))?;
        for (label, draw) in &mut properties.draw_functions {
            if let Some(&replacement) = draws.0.get(label) {
                *draw = replacement;
            }
        }
    }
    Ok(())
}

/// The transparent and post-OIT phases assign independent IDs to tooltip draws.
#[derive(Resource)]
pub(super) struct TooltipPostResolve {
    transparent: DrawFunctionId,
    post:        DrawFunctionId,
}

impl TooltipPostResolve {
    pub(super) fn select(
        &self,
        source: DrawFunctionId,
        ordinary: DrawFunctionId,
    ) -> DrawFunctionId {
        if source == self.transparent {
            self.post
        } else {
            ordinary
        }
    }
}
