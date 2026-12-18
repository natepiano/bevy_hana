//! Rendering systems for diegetic UI panels and text.

/// The encase storage writer is the byte-layout oracle for direct GPU records.
#[cfg(test)]
pub(crate) fn encase_storage_bytes<T>(value: &T) -> Result<Vec<u8>, String>
where
    T: ?Sized
        + bevy::render::render_resource::ShaderType
        + bevy::render::render_resource::encase::internal::WriteInto,
{
    let mut buffer = bevy::render::render_resource::encase::StorageBuffer::new(Vec::new());
    buffer.write(value).map_err(|error| error.to_string())?;
    Ok(buffer.into_inner())
}

mod analytic_line_probe;
mod analytic_paths;
mod ancestor_visibility;
mod batch_key;
mod batch_store;
pub(crate) mod clip;
mod constants;
mod dirty;
pub(crate) mod display_compensation;
mod draw_order;
mod fill_batch;
mod image_batch;
mod image_material;
mod material;
#[cfg(test)]
mod material_slot_lifetime_probe;
mod material_table;
mod panel_geometry;
mod panel_shapes;
mod panel_text;
mod precompose;
pub(crate) mod text_shaping;
mod transparency;
mod view_layers;
mod world_text;

pub use analytic_line_probe::AnalyticLine;
pub use analytic_line_probe::AnalyticLineProbe;
pub use analytic_line_probe::AnalyticLineProbePlugin;
use analytic_paths::AnalyticPathPlugin;
pub(crate) use analytic_paths::AtlasPublication;
pub(crate) use analytic_paths::AtlasState;
pub(crate) use analytic_paths::BandRecord;
pub(crate) use analytic_paths::Bounds;
pub(crate) use analytic_paths::ContourRole;
pub(crate) use analytic_paths::CurveRecord;
pub(crate) use analytic_paths::DEFAULT_BAND_COUNT;
pub(crate) use analytic_paths::GeometryDirty;
pub(crate) use analytic_paths::MaterialDirty;
pub(crate) use analytic_paths::PackedPath;
pub(crate) use analytic_paths::PackedPathRecord;
pub(crate) use analytic_paths::PathAtlas;
pub(crate) use analytic_paths::PathAtlasHandles;
pub(crate) use analytic_paths::PathBatchKey;
pub(crate) use analytic_paths::PathBatchResources;
pub(crate) use analytic_paths::PathContour;
pub(crate) use analytic_paths::PathExtendedMaterial;
#[allow(unused_imports, reason = "render module compatibility surface")]
pub(crate) use analytic_paths::PathExtension;
pub(crate) use analytic_paths::PathMaterialBuffers;
pub(crate) use analytic_paths::PathOutline;
pub(crate) use analytic_paths::PathQuadRecord;
pub(crate) use analytic_paths::PathRenderRecord;
pub(crate) use analytic_paths::PlacementDirty;
pub use analytic_paths::PostOitResolveText3d;
pub(crate) use analytic_paths::QuadraticSegment;
pub(crate) use analytic_paths::RenderMode;
pub(crate) use analytic_paths::TextFitMode;
pub(crate) use analytic_paths::TextRunBatchStore;
pub(crate) use analytic_paths::analytic_material_slot_candidate;
pub(crate) use analytic_paths::build_packed_path;
pub use analytic_paths::draws_analytic_paths;
#[cfg(test)]
pub(crate) use analytic_paths::path_material_oit_paint_order;
pub(crate) use analytic_paths::set_path_material_atlas;
pub(crate) use analytic_paths::set_path_material_record_buffers;
pub(crate) use analytic_paths::set_path_material_table_buffer;

/// Routes a live text batch for atlas publication tests.
#[cfg(test)]
pub(crate) fn glyph_atlas_test_batch(
    batches: &mut TextRunBatchStore,
    materials: &mut Assets<PathExtendedMaterial>,
    atlas: &PathAtlasHandles,
) -> Result<Handle<PathExtendedMaterial>, &'static str> {
    let base = default_panel_material();
    let key = PathBatchKey {
        display_target:         PanelDisplayTarget::World,
        z_index:                0.into(),
        z_index_rank:           DrawZIndexRank::default(),
        batch_family:           DrawBatchFamily::Text,
        tooltip_owner:          None,
        shadow:                 VisualShadow::Cast,
        layers:                 BatchRenderLayers(bevy::camera::visibility::RenderLayers::default()),
        pipeline_compatibility: batch_key::PipelineCompatibility::from(&base),
        resource_compatibility: batch_key::ResourceCompatibility::from(&base),
    };
    let material = materials.add(PathExtendedMaterial {
        base,
        extension: analytic_paths::text_vertex_pull(
            AlphaMode::Blend,
            0.0,
            AntiAlias::default(),
            PathMaterialBuffers {
                curves:       atlas.curves.clone(),
                bands:        atlas.bands.clone(),
                path_records: atlas.path_records.clone(),
                // Publication tests do not upload the per-batch record buffers.
                instances:    atlas.curves.clone(),
                run_records:  atlas.path_records.clone(),
            },
        ),
    });
    batches.upsert_run(
        key.clone(),
        crate::text::RunStorageKey::from(Entity::from_bits(1)),
        DrawOrderIndex::default(),
        vec![PathQuadRecord {
            rect_size: Vec2::ONE,
            uv_size: Vec2::ONE,
            box_uv_size: Vec2::ONE,
            ..PathQuadRecord::zeroed()
        }],
        PathRenderRecord {
            transform: Mat4::IDENTITY,
            brightness: crate::Brightness::FULL.factor(),
            ..PathRenderRecord::zeroed()
        },
    );
    let batch = batches.get_mut(&key).ok_or("routed batch is missing")?;
    batch.entity = Some(Entity::from_bits(2));
    batch.gpu = Some(PathBatchResources {
        instances:    atlas.curves.clone(),
        run_table:    atlas.path_records.clone(),
        mesh:         Handle::default(),
        material:     material.clone(),
        capacity:     1,
        run_capacity: 1,
    });
    Ok(material)
}
pub use ancestor_visibility::AncestorVisibility;
pub(crate) use batch_key::BatchAlphaMode;
pub(crate) use batch_key::BatchRenderLayers;
pub(crate) use batch_key::VisualShadow;
pub(crate) use batch_key::batch_summary;
use bevy::camera::CameraUpdateSystems;
use bevy::core_pipeline::oit::OrderIndependentTransparencySettings;
use bevy::extract::ExtractSchedule;
use bevy::log::warn_once;
#[cfg(test)]
use bevy::prelude::AlphaMode;
use bevy::prelude::App;
use bevy::prelude::AssetApp;
use bevy::prelude::AssetEvent;
use bevy::prelude::AssetId;
use bevy::prelude::Assets;
use bevy::prelude::Component;
use bevy::prelude::DetectChanges;
#[cfg(test)]
use bevy::prelude::Entity;
use bevy::prelude::GlobalTransform;
use bevy::prelude::Handle;
use bevy::prelude::IntoScheduleConfigs;
use bevy::prelude::Local;
use bevy::prelude::Mat4;
use bevy::prelude::MessageReader;
use bevy::prelude::Plugin;
use bevy::prelude::PostUpdate;
use bevy::prelude::Query;
use bevy::prelude::Reflect;
use bevy::prelude::ReflectComponent;
use bevy::prelude::ReflectResource;
use bevy::prelude::Res;
use bevy::prelude::ResMut;
use bevy::prelude::Resource;
use bevy::prelude::StandardMaterial;
use bevy::prelude::SystemSet;
use bevy::prelude::Update;
#[cfg(test)]
use bevy::prelude::Vec2;
use bevy::prelude::Vec3;
use bevy::prelude::Window;
use bevy::prelude::With;
use bevy::render::Render;
use bevy::render::RenderApp;
use bevy::render::RenderSystems;
use bevy::render::render_phase::DrawFunctionId;
use bevy::window::PrimaryWindow;
#[cfg(test)]
use bytemuck::Zeroable;
pub(crate) use dirty::Dirty;
pub use display_compensation::DisplayCompensatedVertexColors;
use display_compensation::DisplayCompensationPlugin;
pub use display_compensation::DisplayCompensationReadiness;
pub(crate) use draw_order::CommandIndex;
pub(crate) use draw_order::DrawOrder;
#[cfg(test)]
use draw_order::DrawOrderIndex;
#[cfg(test)]
use draw_order::DrawZIndexRank;
pub(crate) use draw_order::ElementIndex;
#[expect(
    unused_imports,
    reason = "Phase 2 publishes shared ordinals before Phase 9 panel-shape routing consumes them"
)]
pub(crate) use draw_order::PrimitiveOrdinal;
#[expect(
    unused_imports,
    reason = "Phase 2 publishes shared ordinals before Phase 9 panel-shape routing consumes them"
)]
pub(crate) use draw_order::ShapeOrdinal;
use fill_batch::FillBatchPlugin;
pub(crate) use fill_batch::SdfExtendedMaterial;
use fill_batch::WorldPanelPlane;
pub(crate) use fill_batch::set_sdf_material_table_buffer;
use hana_kana::CascadeRootResource;
use image_batch::ImageBatchPlugin;
#[cfg(test)]
use material::PanelDisplayTarget;
pub(crate) use material::apply_sidedness;
pub use material::default_panel_material;
pub(crate) use material::material_asset_for_frame;
pub(crate) use material_table::MaterialTableAppendReady;
use material_table::MaterialTablePlugin;
pub(crate) use panel_geometry::CapturedCameraRay;
pub use panel_geometry::PanelGeometryBuild;
pub(crate) use panel_geometry::PanelGeometryPlugin;
pub use panel_geometry::PanelInteractionMesh;
pub(crate) use panel_geometry::ResolvedSdfSurfaceRegistry;
pub(crate) use panel_geometry::SurfaceEvictionCause;
pub(crate) use panel_geometry::project_flat_panel_hit;
pub(crate) use panel_geometry::project_flat_panel_ray_hit;
use panel_shapes::PanelShapePlugin;
pub(crate) use panel_shapes::remove_panel_relationship as remove_panel_shape_relationship;
pub use panel_text::DiegeticTextBatch;
pub use panel_text::DiegeticTextMut;
pub use panel_text::FirstTextBatchPipeline;
pub use panel_text::PanelText;
pub use panel_text::PanelTextLayout;
pub use panel_text::PanelTextReader;
pub use panel_text::PanelTextRuns;
pub use panel_text::QueuedTextPipelineCandidate;
pub(in crate::render) use panel_text::TextBatchPhaseMembership;
pub use panel_text::TextEdit;
pub use panel_text::TextPipelineStartup;
use panel_text::TextRenderPlugin;
pub use panel_text::TextRunOf;
pub(in crate::render) use panel_text::extract_text_batch_entities;
pub(in crate::render) use panel_text::observe_first_text_phase_item;
pub(in crate::render) use panel_text::warm_text_pipeline;
pub use transparency::StableTransparency;
pub(crate) use view_layers::PrivateViewLayer;
pub(crate) use view_layers::PrivateViewLayerAllocator;
pub(crate) use view_layers::PrivateViewLayers;
#[cfg(feature = "typography_overlay")]
pub(crate) use world_text::ComputedWorldText;
pub use world_text::DrawnTextBounds;
pub use world_text::TextContent;
pub use world_text::WorldTextReady;
#[cfg(feature = "typography_overlay")]
pub(crate) use world_text::emit_computed_world_text;

use crate::cascade;
use crate::cascade::CascadeSet;
use crate::cascade::SdfMaterial;
use crate::cascade::ShapeMaterial;
use crate::cascade::TextMaterial;
use crate::constants::DIAGNOSTIC_LOG_TARGET;
#[cfg(test)]
use crate::layout::DrawBatchFamily;

/// The transparent and post-OIT phases assign independent IDs to tooltip draws.
#[derive(Resource)]
struct TooltipPostResolve {
    transparent: DrawFunctionId,
    post:        DrawFunctionId,
}

impl TooltipPostResolve {
    fn select(&self, source: DrawFunctionId, ordinary: DrawFunctionId) -> DrawFunctionId {
        if source == self.transparent {
            self.post
        } else {
            ordinary
        }
    }
}

/// Places readable content on the opposite face of its stock.
#[derive(Clone, Copy)]
struct ReadableBackPlacement {
    stock_to_world: Mat4,
    world_to_stock: Mat4,
}

impl From<&GlobalTransform> for ReadableBackPlacement {
    fn from(stock: &GlobalTransform) -> Self {
        let stock_to_world = stock.to_matrix();
        Self {
            stock_to_world,
            world_to_stock: stock_to_world.inverse(),
        }
    }
}

impl ReadableBackPlacement {
    fn point(self, world: Vec3) -> Vec3 {
        let stock = self.world_to_stock.transform_point3(world);
        self.stock_to_world
            .transform_point3(turn_about_stock_up(stock))
    }

    fn vector(self, world: Vec3) -> Vec3 {
        let stock = self.world_to_stock.transform_vector3(world);
        self.stock_to_world
            .transform_vector3(turn_about_stock_up(stock))
    }

    fn transform(self, front: Mat4) -> Mat4 {
        Mat4::from_cols(
            self.vector(front.x_axis.truncate()).extend(0.0),
            self.vector(front.y_axis.truncate()).extend(0.0),
            self.vector(front.z_axis.truncate()).extend(0.0),
            self.point(front.w_axis.truncate()).extend(1.0),
        )
    }

    fn plane(self, mut front: WorldPanelPlane) -> WorldPanelPlane {
        let stock_origin = self.stock_to_world.w_axis.truncate();
        front.coefficients.w = 2.0f32.mul_add(
            -front.coefficients.truncate().dot(stock_origin),
            -front.coefficients.w,
        );
        front
    }
}

const fn turn_about_stock_up(point: Vec3) -> Vec3 { Vec3::new(-point.x, point.y, -point.z) }

/// Marks a world tooltip whose SDF, text, and OIT draws share a front depth band.
#[derive(Component)]
pub(crate) struct TooltipDepthPriority;

/// Reverse-Z depth added to world tooltip draws after panel-local ordering.
const TOOLTIP_NDC_DEPTH_PRIORITY: f32 = 0.000_1;

/// `PostUpdate` phase that spawns and despawns a panel's child entities —
/// text runs, glyph meshes, and SDF geometry.
///
/// Any system that reads a panel's [`Children`](bevy::prelude::Children) to act
/// on the child set — notably screen-space
/// [`RenderLayers`](bevy::camera::visibility::RenderLayers) propagation — must
/// be ordered `.after` this set. Reading the hierarchy mid-phase observes a
/// child that a reification system is despawning the same frame, which then
/// queues a command against an already-despawned entity and panics. Ordering
/// after the set inserts the sync point that applies those despawns (and the
/// `ChildOf` hooks that prune `Children`) first.
#[derive(SystemSet, Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum PanelChildSystems {
    /// Reification and mesh-build of every panel child entity.
    Build,
}

/// Anti-aliasing applied to slug glyph edges, across all text materials.
///
/// Two orthogonal mechanisms back this, both running inside the coverage shader
/// (no extra pass, and they survive OIT, which forces `Msaa::Off`):
/// - a **screen-space band** sizes the edge ramp from the distance gradient so it stays ~1px per
///   screen axis — this keeps glyph edges crisp at grazing angles, where the scalar design-space
///   band otherwise widens the ramp into a blur.
/// - **anisotropic supersampling** strides several coverage samples along the foreshortened
///   footprint axis (one head-on, more as the angle steepens). Its one visible job is erasing the
///   wing a single band sample leaves off a sharp convex corner — and that wing only appears on
///   sharp convex corners at the most extreme viewing angles. Everywhere else it is a no-op.
///
/// The variants are the useful points on that quality/cost ladder.
///
/// This type is its own cascade root resource: insert it to set the mode every
/// entity inherits, and override it per
/// [`override_anti_alias`](crate::cascade::CascadeEntityCommandsExt::override_anti_alias)
/// (line elements override via [`El::anti_alias`](crate::El::anti_alias)).
///
/// # Performance
///
/// Cost is per text fragment and scales with how many pixels text covers.
/// [`Anisotropic`](Self::Anisotropic) is nearly free — one extra `fwidth` over the
/// baseline single sample. [`Supersample`](Self::Supersample) evaluates coverage at
/// four fixed sub-pixel points; [`Both`](Self::Both) instead strides one sample per
/// unit of footprint anisotropy (one head-on, up to 16 at the steepest grazing
/// angles), so it pays the cost only where the footprint is foreshortened. A frame
/// dense with large grazing text is where dropping to [`Anisotropic`](Self::Anisotropic)
/// — or [`Off`](Self::Off) — reclaims fill-rate.
#[derive(Resource, Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
#[reflect(Resource)]
pub enum AntiAlias {
    /// Scalar band, one sample. Edges blur at grazing angles and the sharp-corner
    /// wing shows. Mainly a reference.
    Off,
    /// Screen-space band, one sample. Crisp edges at every angle for almost no cost;
    /// the sharp-corner wing at the most extreme viewing angles remains.
    Anisotropic,
    /// Scalar band, four samples. Integrates the footprint, but without the
    /// screen-space band edges still blur at grazing — mainly a reference point.
    Supersample,
    /// Screen-space band plus anisotropic supersampling. Crisp edges at every angle
    /// AND erases the sharp-corner wing that the band alone leaves at the most
    /// extreme viewing angles. Highest cost.
    #[default]
    Both,
}

/// `PathRenderRecord::aa_flags` bit for footprint supersampling. Mirrored by
/// `AA_FLAG_SUPERSAMPLE` in `analytic_path.wesl`.
const AA_FLAG_SUPERSAMPLE: u32 = 1;

/// `PathRenderRecord::aa_flags` bit for the screen-space anisotropic edge band.
/// Mirrored by `AA_FLAG_BAND` in `analytic_path.wesl`.
const AA_FLAG_BAND: u32 = 1 << 1;

impl AntiAlias {
    /// Whether this mode supersamples the footprint (multiple samples vs. one).
    #[must_use]
    pub const fn supersamples(self) -> bool { matches!(self, Self::Supersample | Self::Both) }

    /// Whether this mode uses the screen-space anisotropic band (vs. scalar).
    #[must_use]
    pub const fn anisotropic(self) -> bool { matches!(self, Self::Anisotropic | Self::Both) }

    /// The `PathRenderRecord::aa_flags` encoding of this mode — the one enum→bits
    /// conversion site, so the GPU encoding cannot drift from the variants.
    #[must_use]
    const fn aa_flags(self) -> u32 {
        let supersample = if self.supersamples() {
            AA_FLAG_SUPERSAMPLE
        } else {
            0
        };
        let band = if self.anisotropic() { AA_FLAG_BAND } else { 0 };
        supersample | band
    }
}

/// Mirrors [`AntiAlias`] into every text material's `supersample` and `aa_band`
/// uniforms whenever the setting changes. Per-record `aa_flags` are not
/// refreshed here: `AntiAlias` is its own cascade root resource, so changing it
/// re-resolves every participant's `Resolved<AntiAlias>` and re-packs their run
/// records.
fn sync_anti_alias(setting: Res<AntiAlias>, mut materials: ResMut<Assets<PathExtendedMaterial>>) {
    if !setting.is_changed() {
        return;
    }
    for (_, material) in materials.iter_mut() {
        analytic_paths::set_path_material_anti_alias(material, *setting);
    }
}

/// Minimum on-screen width for hairline-dilated strokes (panel lines and
/// analytic lines), in logical pixels. The shader dilates any thinner stroke
/// up to this width, at full alpha.
///
/// The applied device-pixel value is `logical_px ×` the primary window's
/// scale factor, with a scale-dependent floor: 1.0 device pixels below
/// scale 2, 1.5 at scale 2 and above.
#[derive(Resource, Clone, Copy, Debug, PartialEq, Reflect)]
#[reflect(Resource)]
pub struct HairlineWidth {
    /// Target stroke width in logical pixels.
    pub logical_px: f32,
    /// What happens to a stroke whose natural width falls below the floor.
    ///
    /// This field is the [`HairlineFade`] cascade root value — the policy every
    /// entity inherits. Line elements override it per panel via
    /// [`override_hairline_fade`](crate::cascade::CascadeEntityCommandsExt::override_hairline_fade),
    /// per element via [`El::hairline_fade`](crate::El::hairline_fade), or
    /// per line via [`PanelLine::hairline_fade`](crate::PanelLine::hairline_fade).
    pub fade:       HairlineFade,
}

impl CascadeRootResource<HairlineFade> for HairlineWidth {
    fn root(&self) -> HairlineFade { self.fade }

    fn from_root(root: HairlineFade) -> Self {
        Self {
            fade: root,
            ..Self::default()
        }
    }
}

impl Default for HairlineWidth {
    fn default() -> Self {
        Self {
            logical_px: 1.0,
            fade:       HairlineFade::Full,
        }
    }
}

/// Policy for strokes dilated up to the [`HairlineWidth`] floor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub enum HairlineFade {
    /// Dilate sub-floor strokes to the floor at full alpha (every stroke stays
    /// uniformly visible at any distance).
    #[default]
    Full,
    /// Dilate to the floor but scale alpha by
    /// `(natural_width / floor)^exponent`, so a stroke fades out as its
    /// natural on-screen width shrinks below the floor — a distance LOD for
    /// thin marks such as ruler ticks. Exponent `1.0` matches natural
    /// coverage; higher exponents fade sooner. Text glyphs are exempt
    /// structurally: their curves carry no dilating stroke width, so their
    /// fade factor is always 1.
    Fade {
        /// Fade curve exponent; must be positive and finite.
        exponent: f32,
    },
}

impl HairlineFade {
    /// The `CurveRecord::fade_exponent` encoding of this policy: `0.0`
    /// disables fade (`Full`), any positive value is the `Fade` exponent. The
    /// one validation site — the resource is Reflect/BRP-mutable, so a
    /// non-finite or non-positive exponent can arrive at runtime and falls
    /// back to `Full`.
    #[must_use]
    fn fade_exponent(self) -> f32 {
        match self {
            Self::Full => 0.0,
            Self::Fade { exponent } => {
                if exponent.is_finite() && exponent > 0.0 {
                    exponent
                } else {
                    warn_once!(
                        target: DIAGNOSTIC_LOG_TARGET, "HairlineFade::Fade exponent {exponent} is not positive and finite; \
                         rendering as HairlineFade::Full"
                    );
                    0.0
                }
            },
        }
    }
}

/// Floor for the applied hairline width at scale factor ≥ 2 — see
/// [`HairlineWidth`].
const HAIRLINE_MIN_DEVICE_PX_HIGH_DPI: f32 = 1.5;

/// Floor below scale factor 2 — the minimum applied hairline width when there
/// are few device pixels per stroke.
const HAIRLINE_MIN_DEVICE_PX_LOW_DPI: f32 = 1.0;

/// Mirrors [`HairlineWidth`] × window scale factor into every text material's
/// `hairline_min_px` uniform: all materials when the applied value changes,
/// plus newly added materials (which carry a constructor default).
fn sync_hairline_width(
    hairline_width: Res<HairlineWidth>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut materials: ResMut<Assets<PathExtendedMaterial>>,
    mut material_events: MessageReader<AssetEvent<PathExtendedMaterial>>,
    mut applied_device_px: Local<Option<f32>>,
) {
    let scale_factor = windows.iter().next().map_or(1.0, Window::scale_factor);
    let floor = if scale_factor >= 2.0 {
        HAIRLINE_MIN_DEVICE_PX_HIGH_DPI
    } else {
        HAIRLINE_MIN_DEVICE_PX_LOW_DPI
    };
    let device_px = (hairline_width.logical_px * scale_factor).max(floor);
    if *applied_device_px != Some(device_px) {
        *applied_device_px = Some(device_px);
        material_events.clear();
        for (_, material) in materials.iter_mut() {
            analytic_paths::set_path_material_hairline(material, device_px);
        }
        return;
    }
    let added: Vec<AssetId<PathExtendedMaterial>> = material_events
        .read()
        .filter_map(|event| match event {
            AssetEvent::Added { id } => Some(*id),
            _ => None,
        })
        .collect();
    for id in added {
        if let Some(mut material) = materials.get_mut(id) {
            analytic_paths::set_path_material_hairline(&mut material, device_px);
        }
    }
}

/// Mirrors the primary window's device pixels per logical pixel into every
/// SDF material: all materials when the value changes, plus newly added ones.
fn sync_sdf_logical_pixel_scale(
    windows: Query<&Window, With<PrimaryWindow>>,
    mut materials: ResMut<Assets<SdfExtendedMaterial>>,
    mut material_events: MessageReader<AssetEvent<SdfExtendedMaterial>>,
    mut applied_scale: Local<Option<f32>>,
) {
    let scale = windows
        .iter()
        .next()
        .map_or(1.0, Window::scale_factor)
        .max(1.0);
    if *applied_scale != Some(scale) {
        *applied_scale = Some(scale);
        material_events.clear();
        for (_, material) in materials.iter_mut() {
            fill_batch::set_sdf_material_logical_pixel_scale(material, scale);
        }
        return;
    }
    let added: Vec<AssetId<SdfExtendedMaterial>> = material_events
        .read()
        .filter_map(|event| match event {
            AssetEvent::Added { id } => Some(*id),
            _ => None,
        })
        .collect();
    for id in added {
        if let Some(mut material) = materials.get_mut(id) {
            fill_batch::set_sdf_material_logical_pixel_scale(&mut material, scale);
        }
    }
}

/// Umbrella render plugin — registers the render-side sub-plugins
/// (slug text, SDF panel geometry).
pub(crate) struct RenderPlugin;

pub(crate) fn seed_default_material_cascades(app: &mut App) {
    // Guarded: `init_asset` replaces an existing `Assets` store outright,
    // orphaning every material handle created by earlier plugins. Only init
    // when absent (headless tests); real apps already have it from bevy.
    if !app.world().contains_resource::<Assets<StandardMaterial>>() {
        app.init_asset::<StandardMaterial>();
    }
    // `CascadePlugin::build` has already inserted each of these roots holding
    // the empty handle that `CascadeRoot::root_default` returns. Seeding
    // replaces only that empty handle, so a consumer that inserted its own root
    // material before `DiegeticUiPlugin` keeps it.
    let seed_sdf = holds_empty_handle(
        app.world()
            .get_resource::<SdfMaterial>()
            .map(|root| &root.0),
    );
    let seed_text = holds_empty_handle(
        app.world()
            .get_resource::<TextMaterial>()
            .map(|root| &root.0),
    );
    let seed_shape = holds_empty_handle(
        app.world()
            .get_resource::<ShapeMaterial>()
            .map(|root| &root.0),
    );
    if !(seed_sdf || seed_text || seed_shape) {
        return;
    }
    let default_material = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(default_panel_material());
    if seed_sdf {
        app.insert_resource(SdfMaterial(default_material.clone()));
    }
    if seed_text {
        app.insert_resource(TextMaterial(default_material.clone()));
    }
    if seed_shape {
        app.insert_resource(ShapeMaterial(default_material));
    }
}

/// Reports whether a material cascade root is absent or still holds the empty
/// handle it was built with.
fn holds_empty_handle(current: Option<&Handle<StandardMaterial>>) -> bool {
    current.is_none_or(|handle| *handle == Handle::default())
}

impl Plugin for RenderPlugin {
    fn build(&self, app: &mut App) {
        seed_default_material_cascades(app);
        transparency::install_oit_depth_precision(app);

        app.add_plugins((
            cascade::cascade_plugin::<SdfMaterial>(),
            cascade::cascade_plugin::<TextMaterial>(),
            cascade::cascade_plugin::<ShapeMaterial>(),
        ));

        app.add_plugins(DisplayCompensationPlugin);
        app.add_plugins((
            MaterialTablePlugin,
            AnalyticPathPlugin,
            FillBatchPlugin,
            ImageBatchPlugin,
            TextRenderPlugin,
            PanelGeometryPlugin,
            PanelShapePlugin,
        ))
        .init_resource::<AntiAlias>()
        .init_resource::<HairlineWidth>()
        // Bevy registers the OIT type without `ReflectComponent`; this enables
        // reflection-based (BRP) edits of OIT settings on a live camera.
        .register_type_data::<OrderIndependentTransparencySettings, ReflectComponent>()
        // The material-uniform writes must land before propagation so a global
        // change reaches every `Resolved<A>` the same frame.
        .add_systems(
            Update,
            (
                sync_anti_alias,
                sync_hairline_width,
                sync_sdf_logical_pixel_scale,
            )
                .before(CascadeSet::Propagate),
        )
        .add_systems(
            PostUpdate,
            transparency::fit_oit_fragment_pool_to_device.after(CameraUpdateSystems),
        )
        .add_observer(transparency::on_stable_transparency_added)
        .add_observer(transparency::on_stable_transparency_removed)
        .add_observer(transparency::on_screen_space_camera_added);

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .init_resource::<TextBatchPhaseMembership>()
                .init_resource::<TextPipelineStartup>()
                .add_systems(ExtractSchedule, extract_text_batch_entities)
                .add_systems(
                    Render,
                    warm_text_pipeline.in_set(RenderSystems::CreateViews),
                )
                .add_systems(
                    Render,
                    observe_first_text_phase_item
                        .after(RenderSystems::PhaseSort)
                        .before(RenderSystems::Prepare),
                );
        }
    }
}
