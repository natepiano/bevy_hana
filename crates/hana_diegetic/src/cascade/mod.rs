//! Diegetic cascade attributes and typed public commands.
//!
//! `hana_kana` owns authored [`Cascade`], the explicit [`CascadeFrom`]
//! relationship, propagation, and [`Resolved`] caches. This module declares
//! the diegetic cascade attributes and exposes domain-specific command and
//! reader names.

mod attributes;
mod cascade_set;
mod constants;
mod defaults;
mod resolved;

pub use attributes::CascadeEntityCommandsExt;
pub(crate) use attributes::apply_cascade_override;
pub(crate) use attributes::remove_cascade_override;
pub use attributes::resolved_anti_alias;
pub use attributes::resolved_font_unit;
pub use attributes::resolved_glyph_shadow_mode;
pub use attributes::resolved_hairline_fade;
pub use attributes::resolved_hdr_text_coverage_bias;
pub use attributes::resolved_lighting;
pub use attributes::resolved_sdf_material;
pub use attributes::resolved_shadow_casting;
pub use attributes::resolved_shape_material;
pub use attributes::resolved_sidedness;
pub use attributes::resolved_text_alpha;
pub use attributes::resolved_text_material;
pub use cascade_set::CascadeSet;
pub(crate) use constants::CASCADE_ATTRIBUTE_BYTES;
pub use defaults::PanelDefaults;
pub use hana_kana::Brightness;
pub(crate) use hana_kana::Cascade;
pub(crate) use hana_kana::CascadeAttribute;
pub(crate) use hana_kana::CascadeFrom;
pub(crate) use hana_kana::CascadePlugin;
pub(crate) use hana_kana::Resolved;
pub(crate) use resolved::BrightnessDefault;
pub(crate) use resolved::CascadeRoot;
pub use resolved::FontUnit;
pub use resolved::HdrTextCoverageBias;
pub use resolved::SdfMaterial;
pub use resolved::ShapeMaterial;
pub use resolved::TextAlpha;
pub use resolved::TextMaterial;

pub(crate) fn cascade_plugin<A: CascadeRoot>() -> CascadePlugin<A, A::Root> {
    CascadePlugin::new(A::root_default())
        .with_combine(A::combine)
        .with_root_resource()
}
