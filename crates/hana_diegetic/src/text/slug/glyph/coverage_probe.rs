//! Coverage-model tests for the slug text anti-aliasing path.
//!
//! These tests do NOT run the real shader — WGSL executes on the GPU and cannot
//! be called from a Rust test. They exercise three things instead:
//!
//! - the real glyph **packer** (`build_packed_glyph`, the band/curve records, `DEFAULT_BAND_COUNT`)
//!   — production code; if it changes, these numbers move,
//! - a Rust **debugging model of the `analytic_path.wesl` coverage math** (`Probe`) — both the
//!   `aa_band` path (`signed_distance` / `band_coverage`, inside-negative) and the Off/Supersample
//!   `distance_terms_coverage` path (inside-positive smoothstep), including per-curve hairline
//!   dilation and the hairline fade factor. The `distance_terms_coverage` model covers the
//!   Off/Supersample sign convention, which an `aa_band`-only model would miss, plus the analytic
//!   band floor and the size-dependent band floor,
//! - an independent brute-force **ground truth** (`GroundTruth`) that counts inside/outside over
//!   the footprint with no bands at all.
//!
//! Each test compares the band model against the brute-force ground truth and
//! locks in a fact the shader design rests on:
//! 1. a single coverage sample over-covers a sharp convex corner under a grazing footprint (the
//!    "wing"), and the over-coverage is inherent to the single-sample model — it persists even with
//!    exact distance and band,
//! 2. the anisotropic stride (`aniso_shader_fix`, `per_band = d_minor + d_major/N`) brings corner
//!    coverage back to ground truth, and beats a fixed 4-tap supersample — which is why the fix
//!    strides along the foreshortened axis rather than sampling a fixed grid,
//! 3. the stride does not alias a straight edge.
//!
//! `Probe` is a lab bench for coverage problems, not a lockstep checksum for
//! every shader edit. Update it when changing coverage math or when visual
//! debugging is not converging on the GPU. It may intentionally lag shader
//! plumbing changes such as imports, comments, entry-point gates, or data-source
//! defines.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::suboptimal_flops,
    clippy::imprecise_flops,
    reason = "line-for-line CPU mirror of the analytic_path.wesl coverage math: the int/f32/u32 casts \
              reproduce the shader's f32()/u32() conversions, and mul_add/cbrt are deliberately \
              avoided so the Rust results match the shader's operation order exactly"
)]

use std::fmt::Write;

use bevy::math::Vec2;
use bevy::math::Vec4;
use hana_kana::ToF32;
use hana_kana::ToUsize;

use super::outline;
use super::outline::Contour;
use super::outline::Glyph;
use crate::LucideIcon;
use crate::render::BandRecord;
use crate::render::Bounds;
use crate::render::ContourRole;
use crate::render::CurveRecord;
use crate::render::DEFAULT_BAND_COUNT;
use crate::render::PackedPath;
use crate::render::PackedPathRecord;
use crate::render::PathQuadRecord;
use crate::render::QuadraticSegment;
use crate::render::TextFitMode;
use crate::text;
use crate::text::FontId;
use crate::text::slug::runtime;
use crate::text::slug::runtime::FontKey;
use crate::text::slug::runtime::GlyphInstance;
use crate::text::slug::runtime::GlyphKey;

type TestResult = Result<(), &'static str>;

const ICON_FONT: &[u8] = include_bytes!("../../../../assets/fonts/lucide.ttf");
const ICON_DISTANCE_TOLERANCE: f32 = 0.001;
const ICON_BOUNDARY_OFFSET: f32 = 0.001;
const BOUNDARY_STRIDE: usize = 37;
const SIZE_STRIDE: usize = 17;
const ICON_BOX_SIZE: f32 = 12.0;
/// Pixels per em of the icon sweep. A curve outside both one-unit margins lies
/// more than sqrt(2) units away. The search radius drops below that distance at
/// 849 pixels per em, so the last two sizes check that range.
const ICON_SWEEP_PIXELS_PER_EM: [f32; 21] = [
    0.5, 1.0, 2.0, 2.9, 3.0, 4.0, 6.0, 8.0, 10.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0, 96.0, 160.0,
    320.0, 640.0, 850.0, 1200.0,
];
/// Pixel size on each axis of the icon sweep, as a share of the full pixel.
const ICON_SWEEP_AXIS_RATIOS: [Vec2; 3] = [Vec2::ONE, Vec2::new(1.0, 0.5), Vec2::new(0.25, 1.0)];
/// Search radii in font units: 32 and 64 pixels per em at Lucide's 1000 units per em.
const ICON_RADIUS_AT_32_PIXELS_PER_EM: f32 = 37.5;
const ICON_RADIUS_AT_64_PIXELS_PER_EM: f32 = 18.75;
/// A pixel in font units that is wider than it is high.
const WIDE_ICON_PIXEL: Vec2 = Vec2::new(30.0, 20.0);

/// Layout size of one em for each text and icon probe.
const TEXT_LAYOUT_SIZE: f32 = 0.05;

const ROOT_EPSILON: f32 = 0.000_01;
const EDGE_FILTER_WIDTH: f32 = 1.2;
const SQRT_3_OVER_2: f32 = 0.866_025_4;
const ISLAND_FADE_START_PX: f32 = 1.08;
const ISLAND_FADE_END_PX: f32 = 1.20;

// Test configuration: a ~40px-tall glyph viewed at a fixed extreme anisotropy.
const PX: f32 = 700.0 / 40.0;
const ANISO: f32 = 12.0;
const GT_SAMPLES: u32 = 24;
// Mirror the shader caps in analytic_path.wesl: the line/circle path
// (corner_wing_reach) and the text band path (aniso_shader_fix) move with their
// shader counterparts.
const MAX_ANISO_SAMPLES: u32 = 16;
const MAX_ANISO_SAMPLES_TEXT: u32 = 64;
/// Footprint orientations whose worst over-coverage point lands on the apex
/// (the acute convex corner). 90° is excluded — there the grazing footprint
/// hits a base corner, a different case.
const GRAZING_ANGLES: [f32; 5] = [0.0, 30.0, 60.0, 120.0, 150.0];

// Golden thresholds (the slack, not the answer — the answer is measured each run
// by the brute-force ground truth). Chosen with margin over the observed values.
const WING_MIN_OVERCOVERAGE: f32 = 0.40;
const MODEL_CAUSE_MIN_OVERCOVERAGE: f32 = 0.35;
const FIX_MAX_ERROR: f32 = 0.08;
const SUPER4_MIN_OVERCOVERAGE: f32 = 0.20;
const FIX_IMPROVEMENT_OVER_SUPER4: f32 = 0.15;
const EDGE_FIX_MAX_ERROR: f32 = 0.06;
// Center-fragment dilation holds the convex-corner cap near the hairline radius
// (~0.9px observed) at any grazing angle; per-sample dilation balloons to 3-8px.
const CORNER_WING_MAX_REACH: f32 = 1.5;

// ---- shader-math debugging model -------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DistanceWalk {
    FullWindow,
    CentreBands,
}

struct Probe {
    record:           PackedPathRecord,
    curves:           Vec<CurveRecord>,
    bands:            Vec<BandRecord>,
    neighbor_witness: NeighborWitness,
    distance_walk:    DistanceWalk,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum NeighborWitness {
    #[default]
    NearestCurve,
    FilterWidth,
}

fn xy(v: Vec4) -> Vec2 { Vec2::new(v.x, v.y) }
fn zw(v: Vec4) -> Vec2 { Vec2::new(v.z, v.w) }

impl Probe {
    fn bounds_min(&self) -> Vec2 { xy(self.record.bounds_min_size) }
    fn bounds_size(&self) -> Vec2 { zw(self.record.bounds_min_size) }

    fn along_y_band_index(&self, point: Vec2) -> u32 {
        let bmin = self.bounds_min();
        let bsize = self.bounds_size();
        let band_count = self.record.band_range.y;
        let normalized_y = ((point.y - bmin.y) / bsize.y.max(ROOT_EPSILON)).clamp(0.0, 0.999_999);
        ((normalized_y * band_count as f32) as u32).min(band_count - 1)
    }

    fn along_x_band_index(&self, point: Vec2) -> u32 {
        let bmin = self.bounds_min();
        let bsize = self.bounds_size();
        let band_count = self.record.band_range.w;
        let normalized_x = ((point.x - bmin.x) / bsize.x.max(ROOT_EPSILON)).clamp(0.0, 0.999_999);
        ((normalized_x * band_count as f32) as u32).min(band_count - 1)
    }

    fn outside_bounds(&self, point: Vec2) -> bool {
        let bmin = self.bounds_min();
        let bmax = bmin + self.bounds_size();
        point.x < bmin.x || point.x > bmax.x || point.y < bmin.y || point.y > bmax.y
    }

    /// Per-lane winding at `point` (`.0` = exempt lane, `.1` = faded lane);
    /// mirrors the shader's `lane_winding_at`.
    fn lane_winding_at(&self, point: Vec2) -> (i32, i32) {
        if self.outside_bounds(point) {
            return (0, 0);
        }
        let band =
            &self.bands[(self.record.band_range.x + self.along_y_band_index(point)) as usize];
        let mut winding = (0, 0);
        for offset in 0..band.count {
            let curve = self.curves[(band.start + offset) as usize];
            if curve.bounds.z < point.x {
                break;
            }
            let value = curve_winding(curve, point);
            if curve.fade_exponent > 0.0 || curve.island_extent_xy != 0 {
                winding.1 += value;
            } else {
                winding.0 += value;
            }
        }
        winding
    }

    fn winding_at(&self, point: Vec2) -> i32 {
        let (exempt, faded) = self.lane_winding_at(point);
        exempt + faded
    }

    /// Mirrors the non-text neighbor probes in the shader's `sample_terms` (`.0` = exempt lane,
    /// `.1` = whole-path union; the lane windings sum to the union's).
    fn lanes_any_outside_neighbor(&self, point: Vec2, edge_width: f32) -> (bool, bool) {
        let right = self.lane_winding_at(point + Vec2::new(edge_width, 0.0));
        let left = self.lane_winding_at(point - Vec2::new(edge_width, 0.0));
        let up = self.lane_winding_at(point + Vec2::new(0.0, edge_width));
        let down = self.lane_winding_at(point - Vec2::new(0.0, edge_width));
        (
            right.0 == 0 || left.0 == 0 || up.0 == 0 || down.0 == 0,
            right.0 + right.1 == 0
                || left.0 + left.1 == 0
                || up.0 + up.1 == 0
                || down.0 + down.1 == 0,
        )
    }

    /// Mirrors the interior-edge flags of the shader's `sample_terms` (`.0` = exempt lane,
    /// `.1` = whole-path union).
    fn lanes_no_outside_neighbor(
        &self,
        terms: &CoverageTerms,
        union_terms: &LaneTerms,
        point: Vec2,
        edge_width: f32,
    ) -> (bool, bool) {
        if self.record.text_em_size > 0.0 && self.neighbor_witness == NeighborWitness::NearestCurve
        {
            let exempt_needs = lane_needs_neighbor_test(&terms.exempt, edge_width);
            let union_needs = lane_needs_neighbor_test(union_terms, edge_width);
            if !exempt_needs && !union_needs {
                return (false, false);
            }
            let primary = if union_needs {
                union_terms
            } else {
                &terms.exempt
            };
            let reach = (primary.adjusted * 1.5).max(edge_width * 0.01);
            let winding = self.lane_winding_at(point - primary.normal * reach);
            let exempt_winding = if exempt_needs
                && union_needs
                && ((terms.exempt.adjusted - union_terms.adjusted).abs() > ROOT_EPSILON
                    || terms.exempt.normal.distance(union_terms.normal) > ROOT_EPSILON)
            {
                let reach = (terms.exempt.adjusted * 1.5).max(edge_width * 0.01);
                self.lane_winding_at(point - terms.exempt.normal * reach)
            } else {
                winding
            };
            return (
                exempt_needs && exempt_winding.0 != 0,
                union_needs && winding.0 + winding.1 != 0,
            );
        }
        if lane_needs_neighbor_test(&terms.exempt, edge_width)
            || lane_needs_neighbor_test(union_terms, edge_width)
        {
            let any_outside = self.lanes_any_outside_neighbor(point, edge_width);
            return (!any_outside.0, !any_outside.1);
        }
        (false, false)
    }

    /// Returns the [`CoverageTerms`] that `band_walk_terms` finds with this probe's
    /// distance walk.
    fn coverage_terms(
        &self,
        point: Vec2,
        scan_width_sq: f32,
        hairline_target: f32,
    ) -> CoverageTerms {
        self.band_walk_terms(point, scan_width_sq, hairline_target, self.distance_walk)
    }

    /// Mirror of the shader's `band_walk_terms`. Returns its [`CoverageTerms`].
    fn band_walk_terms(
        &self,
        point: Vec2,
        scan_width_sq: f32,
        hairline_target: f32,
        walk: DistanceWalk,
    ) -> CoverageTerms {
        let mut terms = CoverageTerms::default();
        let include_winding = !self.outside_bounds(point);
        let search_y_window =
            walk == DistanceWalk::FullWindow && self.record.minimum_feature_size == 0.0;
        let centre = self.along_y_band_index(point);
        let scan_width = scan_width_sq.sqrt();
        let lower_y = point.y - scan_width;
        let (first, last) = if search_y_window {
            (
                self.along_y_band_index(Vec2::new(point.x, lower_y)),
                self.along_y_band_index(point + Vec2::Y * scan_width),
            )
        } else {
            (centre, centre)
        };
        let count = if search_y_window { last - first + 1 } else { 2 };
        for step_index in 0..count {
            let along_x = !search_y_window && step_index == 1;
            let mut index = centre;
            if search_y_window && step_index > 0 {
                index = first + step_index - 1;
                if index >= centre {
                    index += 1;
                }
            }
            let band_index = if along_x {
                self.record.band_range.z + self.along_x_band_index(point)
            } else {
                self.record.band_range.x + index
            };
            let band = &self.bands[band_index.to_usize()];
            for offset in 0..band.count {
                let curve = self.curves[(band.start + offset).to_usize()];
                if along_x {
                    if curve.bounds.w < lower_y {
                        break;
                    }
                    if walk == DistanceWalk::CentreBands
                        && curve.bounds.w - curve.bounds.y <= curve.bounds.z - curve.bounds.x
                    {
                        continue;
                    }
                } else if curve.bounds.z < point.x - scan_width {
                    break;
                }
                if step_index == 0 && include_winding {
                    let winding = curve_winding(curve, point);
                    if curve.fade_exponent > 0.0 || curve.island_extent_xy != 0 {
                        terms.faded.winding += winding;
                    } else {
                        terms.exempt.winding += winding;
                    }
                }
                if search_y_window && step_index > 0 {
                    let owner_y = curve.bounds.y.max(lower_y);
                    let owner = self
                        .along_y_band_index(Vec2::new(point.x, owner_y))
                        .min(last);
                    if owner != index {
                        continue;
                    }
                }
                if curve_bounds_distance_sq(point, curve) <= scan_width_sq {
                    accumulate_nearest(&mut terms, point, curve, hairline_target);
                }
            }
        }
        terms
    }

    /// Verbatim port of `sample_terms` + `signed_distance_terms` (the `aa_band` feeder):
    /// signed distances (`.x` exempt lane, `.y` whole-path union), the faded
    /// lane's winning dilation and fade exponent, and both winning normals.
    fn signed_distance_sample(
        &self,
        point: Vec2,
        scan_width_sq: f32,
        hairline_target: f32,
    ) -> SignedDistanceSample {
        self.sample_with_walk(point, scan_width_sq, hairline_target, self.distance_walk)
    }

    /// Selects the walk from the small-size strength. Tiny text has strength 0 and
    /// reads only the centre bands.
    fn select_distance_walk(&self, small_size_strength: f32) -> DistanceWalk {
        if small_size_strength > 0.0 {
            self.distance_walk
        } else {
            DistanceWalk::CentreBands
        }
    }

    fn make_text_sampler(
        &self,
        scan_width_sq: f32,
        floor_strength: f32,
    ) -> impl Fn(Vec2) -> SignedDistanceSample + '_ {
        let walk = if self.record.minimum_feature_size > 0.0 {
            self.distance_walk
        } else {
            self.select_distance_walk(floor_strength)
        };
        move |point| self.sample_with_walk(point, scan_width_sq, 0.0, walk)
    }

    fn sample_with_walk(
        &self,
        point: Vec2,
        scan_width_sq: f32,
        hairline_target: f32,
        walk: DistanceWalk,
    ) -> SignedDistanceSample {
        let scan_width = scan_width_sq.sqrt();
        let terms = self.band_walk_terms(point, scan_width_sq, hairline_target, walk);
        let union_terms = union_lane(&terms);
        let no_outside = self.lanes_no_outside_neighbor(&terms, &union_terms, point, scan_width);
        SignedDistanceSample {
            sd:               Vec2::new(
                lane_signed_distance(&terms.exempt, scan_width, no_outside.0),
                lane_signed_distance(&union_terms, scan_width, no_outside.1),
            ),
            dilation:         terms.faded.dilation,
            fade_exponent:    terms.fade_exponent,
            island_extent_em: terms.island_extent_em,
            exempt_normal:    terms.exempt.normal,
            union_normal:     union_terms.normal,
            counter_edges:    Vec2::new(terms.exempt.counter_edge, union_terms.counter_edge),
        }
    }

    fn signed_distance(&self, point: Vec2, scan_width_sq: f32, hairline_target: f32) -> Vec2 {
        self.signed_distance_sample(point, scan_width_sq, hairline_target)
            .sd
    }

    fn distance_terms(
        &self,
        point: Vec2,
        pixel: Vec2,
        scan_width_sq: f32,
        hairline_target: f32,
    ) -> CoverageTerms {
        let strength = text_small_size_strength(
            self.record.text_em_size,
            Vec2::X * pixel.x,
            Vec2::Y * pixel.y,
        );
        let walk = self.select_distance_walk(strength);
        self.band_walk_terms(point, scan_width_sq, hairline_target, walk)
    }

    /// Verbatim port of `sample_terms` + `distance_terms_coverage` (the Off/Supersample path):
    /// inside-POSITIVE smoothstep ramps with per-curve dilation, combined as
    /// mix(exempt, union, fade factor) — at factor 1 the path renders as the
    /// unfaded single-winding union, at factor 0 only the exempt
    /// sub-geometry remains.
    fn distance_coverage(
        &self,
        point: Vec2,
        pixel: Vec2,
        dilation_max: f32,
        hairline_target: f32,
    ) -> f32 {
        let edge_width = (pixel.x.max(pixel.y) * EDGE_FILTER_WIDTH).max(ROOT_EPSILON);
        let scan_width = edge_width + dilation_max;
        let scan_width_sq = scan_width * scan_width;
        let terms = self.distance_terms(point, pixel, scan_width_sq, hairline_target);
        let union_terms = union_lane(&terms);
        let no_outside = self.lanes_no_outside_neighbor(&terms, &union_terms, point, edge_width);

        let exempt = lane_coverage(&terms.exempt, edge_width, no_outside.0);
        let union_coverage = lane_coverage(&union_terms, edge_width, no_outside.1);
        let axis_pixels_per_em =
            Vec2::splat(self.record.text_em_size) / pixel.max(Vec2::splat(ROOT_EPSILON));
        let fade = contour_fade_factor(
            terms.faded.dilation,
            hairline_target,
            terms.fade_exponent,
            terms.island_extent_em,
            axis_pixels_per_em,
            self.record.has_island,
        );
        exempt + (union_coverage - exempt) * fade
    }

    /// Full `aa_band` `render_coverage` for a chosen point + footprint (dx, dy).
    /// Returns (`single_sample`, supersampled). Exempt/union bands and signed
    /// distances combine per sample as mix(exempt, union, fade); these probes
    /// carry no fade exponent on their curves, so the fade factor is 1.
    fn aa_band_coverage(&self, point: Vec2, dx: Vec2, dy: Vec2) -> (f32, f32) {
        self.aa_band_coverage_with_floor(point, dx, dy, 0.0, true)
    }

    fn aa_band_coverage_with_floor(
        &self,
        point: Vec2,
        dx: Vec2,
        dy: Vec2,
        em_size: f32,
        analytic_floor: bool,
    ) -> (f32, f32) {
        let pixel = Vec2::new(
            (dx.x.abs() + dy.x.abs()).max(ROOT_EPSILON),
            (dx.y.abs() + dy.y.abs()).max(ROOT_EPSILON),
        );
        let edge_width = (pixel.x.max(pixel.y) * EDGE_FILTER_WIDTH).max(ROOT_EPSILON);
        let scan_width_sq = edge_width.powi(2);

        let floor_strength = if analytic_floor {
            text_small_size_strength(em_size, dx, dy)
        } else {
            0.0
        };
        // Model fwidth(signed_distance) with forward differences across the
        // 2x2 quad, floored by the nearest curve's analytic gradient.
        let sample_at = self.make_text_sampler(scan_width_sq, floor_strength);
        let center = sample_at(point);
        let differences = (sample_at(point + dx).sd - center.sd).abs()
            + (sample_at(point + dy).sd - center.sd).abs();
        let analytic = Vec2::new(
            analytic_band(center.exempt_normal, dx, dy),
            analytic_band(center.union_normal, dx, dy),
        );
        let band = (differences
            + (analytic - differences).max(Vec2::ZERO)
                * floor_strength
                * (Vec2::ONE - center.counter_edges))
            .max(Vec2::splat(ROOT_EPSILON));

        let axis_pixels_per_em = if self.record.has_island != 0 {
            projected_axis_pixels_per_em(dx, dy, self.record.text_em_size)
        } else {
            Vec2::ZERO
        };
        let single = lanes_band_coverage(&center, band, axis_pixels_per_em, self.record.has_island);

        let mut sum = 0.0;
        for (a, b) in [
            (0.375, 0.125),
            (-0.125, 0.375),
            (-0.375, -0.125),
            (0.125, -0.375),
        ] {
            let sample = sample_at(point + a * dx + b * dy);
            sum += lanes_band_coverage(&sample, band, axis_pixels_per_em, self.record.has_island);
        }
        (single, sum * 0.25)
    }

    /// Mirrors the shader's anisotropic stride: stride N samples along the longer
    /// footprint axis, `per_band = d_minor + d_major/N`, floored by the
    /// nearest curve's analytic gradient at the strided pixel size. The
    /// Lipschitz clamp on finite differences removes the spike when a sample
    /// crosses into a band where an edge isn't visible.
    fn aniso_shader_fix(&self, point: Vec2, dx: Vec2, dy: Vec2, max_n: u32) -> f32 {
        self.aniso_shader_fix_with_floor(point, dx, dy, max_n, 0.0, true)
    }

    fn aniso_shader_fix_with_floor(
        &self,
        point: Vec2,
        dx: Vec2,
        dy: Vec2,
        max_n: u32,
        em_size: f32,
        analytic_floor: bool,
    ) -> f32 {
        let strength = if analytic_floor {
            text_small_size_strength(em_size, dx, dy)
        } else {
            0.0
        };
        let coverage = self.aniso_shader_fix_with_floor_strength(point, dx, dy, max_n, strength);
        if self.record.text_em_size <= 0.0 {
            return coverage;
        }
        let pixels_per_em = em_size / dx.length().max(dy.length()).max(ROOT_EPSILON);
        let fit_strength = small_text_fit_strength(pixels_per_em);
        let (exempt_winding, union_winding) = self.lane_winding_at(point);
        let bounds_min = self.bounds_min();
        let bounds_max = bounds_min + self.bounds_size();
        if fit_strength == 0.0
            || exempt_winding + union_winding != 0
            || point.x < bounds_min.x
            || point.x > bounds_max.x
            || point.y < bounds_min.y
            || point.y > bounds_max.y
        {
            return coverage;
        }
        let mut inside = 0;
        for (x, y) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
            let winding = self.lane_winding_at(point + x * dx + y * dy);
            inside += i32::from(winding.0 + winding.1 != 0);
        }
        let mut counter_cap = (inside as f32 * 0.25 + 0.05).clamp(0.08, 1.0);
        if counter_cap > 0.08 && coverage > 0.08 {
            let pixel = Vec2::new(
                (dx.x.abs() + dy.x.abs()).max(ROOT_EPSILON),
                (dx.y.abs() + dy.y.abs()).max(ROOT_EPSILON),
            );
            let edge_width = (pixel.x.max(pixel.y) * EDGE_FILTER_WIDTH).max(ROOT_EPSILON);
            let sample = self.signed_distance_sample(point, edge_width * edge_width, 0.0);
            if sample.counter_edges.y > 0.5 {
                counter_cap = 0.08;
            }
        }
        let cap = 1.0 + (counter_cap - 1.0) * fit_strength;
        coverage.min(cap)
    }

    fn aniso_shader_fix_with_floor_strength(
        &self,
        point: Vec2,
        dx: Vec2,
        dy: Vec2,
        max_n: u32,
        floor_strength: f32,
    ) -> f32 {
        let pixel = Vec2::new(
            (dx.x.abs() + dy.x.abs()).max(ROOT_EPSILON),
            (dx.y.abs() + dy.y.abs()).max(ROOT_EPSILON),
        );
        let edge_width = (pixel.x.max(pixel.y) * EDGE_FILTER_WIDTH).max(ROOT_EPSILON);
        let scan_width_sq = edge_width.powi(2);
        let sample_at = self.make_text_sampler(scan_width_sq, floor_strength);
        let center = sample_at(point);

        let major_is_x = dx.length() >= dy.length();
        let (major, minor, major_len, minor_len) = if major_is_x {
            (dx, dy, dx.length(), dy.length())
        } else {
            (dy, dx, dy.length(), dx.length())
        };
        let n = ((major_len / minor_len.max(ROOT_EPSILON) - ANISO_RATIO_TOLERANCE).ceil() as u32)
            .clamp(1, max_n);
        let pixels_per_em = self.record.text_em_size / major_len.max(ROOT_EPSILON);
        let island_pixels_per_em = if self.record.has_island != 0 {
            projected_axis_pixels_per_em(dx, dy, self.record.text_em_size)
        } else {
            Vec2::ZERO
        };
        let smooth = |start: f32, end: f32| {
            let t = ((pixels_per_em - start) / (end - start)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let cross_strength = smooth(2.9, 4.0) * (1.0 - smooth(9.0, 10.0));
        let major_x_scale = if major_is_x { 1.0 / 3.0 } else { 1.0 };
        let minor_x_scale = if major_is_x { 1.0 } else { 1.0 / 3.0 };
        // sd is 1-Lipschitz, so |Δsd| over a step can't exceed the step length.
        let d_major = (sample_at(point + major).sd - center.sd)
            .abs()
            .min(Vec2::splat(major_len));
        let d_minor = (sample_at(point + minor).sd - center.sd)
            .abs()
            .min(Vec2::splat(minor_len));
        let differences = d_minor * minor_x_scale + d_major * major_x_scale / n as f32;
        let analytic = Vec2::new(
            analytic_band(
                center.exempt_normal,
                minor * minor_x_scale,
                major * major_x_scale / n as f32,
            ),
            analytic_band(
                center.union_normal,
                minor * minor_x_scale,
                major * major_x_scale / n as f32,
            ),
        );
        let per_band =
            floored_band_widths(differences, analytic, floor_strength, center.counter_edges);
        let single_band = if cross_strength < 1.0 {
            let single_differences = d_minor + d_major / n as f32;
            let single_analytic = Vec2::new(
                analytic_band(center.exempt_normal, minor, major / n as f32),
                analytic_band(center.union_normal, minor, major / n as f32),
            );
            floored_band_widths(
                single_differences,
                single_analytic,
                floor_strength,
                center.counter_edges,
            )
        } else {
            per_band
        };

        let mut sum = 0.0;
        for i in 0..n {
            let s = (i as f32 + 0.5) / n as f32 - 0.5;
            if cross_strength <= 0.0 {
                let sample = sample_at(point + s * major);
                sum += lanes_band_coverage(
                    &sample,
                    single_band,
                    island_pixels_per_em,
                    self.record.has_island,
                );
                continue;
            }
            let mut single_coverage = 0.0;
            let mut cross_coverage = 0.0;
            for cross in [-1.0_f32 / 3.0, 0.0, 1.0 / 3.0] {
                let sample = sample_at(point + s * major + cross * dx);
                cross_coverage += lanes_band_coverage(
                    &sample,
                    per_band,
                    island_pixels_per_em,
                    self.record.has_island,
                ) / 3.0;
                if cross == 0.0 && cross_strength < 1.0 {
                    single_coverage = lanes_band_coverage(
                        &sample,
                        single_band,
                        island_pixels_per_em,
                        self.record.has_island,
                    );
                }
            }
            sum += single_coverage + (cross_coverage - single_coverage) * cross_strength;
        }
        sum / n as f32
    }
}

/// Raises each finite-difference band width toward its analytic width by
/// `floor_strength`, except across a counter edge, and keeps it above zero.
fn floored_band_widths(
    differences: Vec2,
    analytic: Vec2,
    floor_strength: f32,
    counter_edges: Vec2,
) -> Vec2 {
    (differences
        + (analytic - differences).max(Vec2::ZERO) * floor_strength * (Vec2::ONE - counter_edges))
        .max(Vec2::splat(ROOT_EPSILON))
}

fn band_coverage(sd: f32, band: f32) -> f32 { (0.5 - sd / band).clamp(0.0, 1.0) }

fn analytic_band(normal: Vec2, dx: Vec2, dy: Vec2) -> f32 {
    Vec2::new(normal.dot(dx), normal.dot(dy))
        .length()
        .max(ROOT_EPSILON)
}

const TEXT_LOW_FULL_PX_PER_EM: f32 = 4.9;
const ANISO_RATIO_TOLERANCE: f32 = 0.001;
const TEXT_LOW_END_PX_PER_EM: f32 = 2.9;
const TEXT_LOW_FADE_SPAN_PX_PER_EM: f32 = TEXT_LOW_FULL_PX_PER_EM - TEXT_LOW_END_PX_PER_EM;

fn small_text_fit_strength(pixels_per_em: f32) -> f32 {
    let smooth = |start: f32, end: f32| {
        let t = ((pixels_per_em - start) / (end - start)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    smooth(5.0, 5.5) * (1.0 - smooth(8.0, 9.0))
}

fn text_small_size_strength(em_size: f32, dx: Vec2, dy: Vec2) -> f32 {
    if em_size <= 0.0 {
        return 1.0;
    }
    let pixels_per_em = em_size / dx.length().max(dy.length()).max(ROOT_EPSILON);
    ((pixels_per_em - TEXT_LOW_END_PX_PER_EM) / TEXT_LOW_FADE_SPAN_PX_PER_EM).clamp(0.0, 1.0)
}

/// Combine exempt and whole-path lanes with the winning contour's fade.
fn lanes_band_coverage(
    sample: &SignedDistanceSample,
    band: Vec2,
    axis_pixels_per_em: Vec2,
    has_island: u32,
) -> f32 {
    let exempt = band_coverage(sample.sd.x, band.x);
    let union = band_coverage(sample.sd.y, band.y);
    let fade = contour_fade_factor(
        sample.dilation,
        0.0,
        sample.fade_exponent,
        sample.island_extent_em,
        axis_pixels_per_em,
        has_island,
    );
    exempt + (union - exempt) * fade
}

struct SignedDistanceSample {
    sd:               Vec2,
    dilation:         f32,
    fade_exponent:    f32,
    island_extent_em: Vec2,
    exempt_normal:    Vec2,
    union_normal:     Vec2,
    counter_edges:    Vec2,
}

/// Mirror of the shader's `LaneTerms`.
struct LaneTerms {
    winding:      i32,
    adjusted:     f32,
    dilation:     f32,
    normal:       Vec2,
    counter_edge: f32,
}

impl Default for LaneTerms {
    fn default() -> Self {
        Self {
            winding:      0,
            adjusted:     1_000_000.0,
            dilation:     0.0,
            normal:       Vec2::X,
            counter_edge: 0.0,
        }
    }
}

/// Mirror of the shader's two-lane `CoverageTerms`: exempt lane =
/// `fade_exponent == 0` curves, faded lane = `fade_exponent > 0` curves.
#[derive(Default)]
struct CoverageTerms {
    exempt:           LaneTerms,
    faded:            LaneTerms,
    fade_exponent:    f32,
    island_extent_em: Vec2,
}

/// Mirror of the shader's `lane_needs_neighbor_test`.
fn lane_needs_neighbor_test(lane: &LaneTerms, edge_width: f32) -> bool {
    lane.winding != 0 && lane.adjusted <= edge_width
}

/// Mirror of the shader's `union_lane`: the whole path's terms rebuilt from
/// the two lanes — windings add (the lanes partition the path's contours),
/// the nearest-silhouette race is the cross-lane min with the winner's
/// dilation.
fn union_lane(terms: &CoverageTerms) -> LaneTerms {
    let faded_wins = terms.faded.adjusted < terms.exempt.adjusted;
    LaneTerms {
        winding:      terms.exempt.winding + terms.faded.winding,
        adjusted:     terms.exempt.adjusted.min(terms.faded.adjusted),
        dilation:     if faded_wins {
            terms.faded.dilation
        } else {
            terms.exempt.dilation
        },
        normal:       if faded_wins {
            terms.faded.normal
        } else {
            terms.exempt.normal
        },
        counter_edge: if faded_wins {
            terms.faded.counter_edge
        } else {
            terms.exempt.counter_edge
        },
    }
}

/// Mirror of the shader's `lane_coverage`.
fn lane_coverage(lane: &LaneTerms, edge_width: f32, no_outside: bool) -> f32 {
    let inside = lane.winding != 0;
    if lane.adjusted > edge_width {
        return if inside { 1.0 } else { 0.0 };
    }
    if inside && no_outside {
        return 1.0;
    }
    let signed_distance = if inside {
        lane.adjusted + 2.0 * lane.dilation
    } else {
        -lane.adjusted
    };
    smoothstep(-edge_width, edge_width, signed_distance)
}

/// Mirror of the shader's `lane_signed_distance`.
fn lane_signed_distance(lane: &LaneTerms, scan_width: f32, no_outside: bool) -> f32 {
    let inside = lane.winding != 0;
    if lane.adjusted > scan_width {
        return if inside { -scan_width } else { scan_width };
    }
    if inside && no_outside {
        return -scan_width;
    }
    if inside {
        -(lane.adjusted + 2.0 * lane.dilation)
    } else {
        lane.adjusted
    }
}

/// Mirror of the shader's `curve_dilation`.
fn curve_dilation(curve: CurveRecord, hairline_target: f32) -> f32 {
    if curve.solver.w <= 0.0 {
        return 0.0;
    }
    ((hairline_target - curve.solver.w) * 0.5).max(0.0)
}

/// Mirror of the shader's `accumulate_nearest`.
fn accumulate_nearest(
    terms: &mut CoverageTerms,
    point: Vec2,
    curve: CurveRecord,
    hairline_target: f32,
) {
    let dilation = curve_dilation(curve, hairline_target);
    let (distance_sq, closest) = curve_distance(point, curve);
    let adjusted = distance_sq.sqrt() - dilation;
    let to_point = point - closest;
    let to_point_len = to_point.length();
    let normal = if to_point_len > ROOT_EPSILON {
        to_point / to_point_len
    } else {
        Vec2::X
    };
    if curve.fade_exponent > 0.0 || curve.island_extent_xy != 0 {
        if adjusted < terms.faded.adjusted {
            terms.faded.adjusted = adjusted;
            terms.faded.dilation = dilation;
            terms.faded.normal = normal;
            terms.faded.counter_edge = f32::from(curve.edge_normal.length_squared() > 2.0);
            terms.fade_exponent = curve.fade_exponent;
            terms.island_extent_em = unpack_island_extent(curve.island_extent_xy);
        }
    } else if adjusted < terms.exempt.adjusted {
        terms.exempt.adjusted = adjusted;
        terms.exempt.dilation = dilation;
        terms.exempt.normal = normal;
        terms.exempt.counter_edge = f32::from(curve.edge_normal.length_squared() > 2.0);
    }
}

/// Mirror of the shader's `hairline_fade_factor`.
fn hairline_fade_factor(dilation: f32, hairline_target: f32, fade_exponent: f32) -> f32 {
    if fade_exponent <= 0.0 || dilation <= 0.0 || hairline_target <= 0.0 {
        return 1.0;
    }
    let natural = (hairline_target - 2.0 * dilation).max(0.0);
    (natural / hairline_target).powf(fade_exponent)
}

fn contour_fade_factor(
    dilation: f32,
    hairline_target: f32,
    fade_exponent: f32,
    island_extent_em: Vec2,
    axis_pixels_per_em: Vec2,
    has_island: u32,
) -> f32 {
    if has_island != 0 && island_extent_em.max_element() > 0.0 {
        let extent_px = (island_extent_em * axis_pixels_per_em).max_element();
        return ((extent_px - ISLAND_FADE_START_PX) / (ISLAND_FADE_END_PX - ISLAND_FADE_START_PX))
            .clamp(0.0, 1.0);
    }
    hairline_fade_factor(dilation, hairline_target, fade_exponent)
}

fn unpack_island_extent(packed: u32) -> Vec2 {
    Vec2::new((packed & 65_535) as f32, (packed >> 16) as f32) / 32_767.5
}

fn projected_axis_pixels_per_em(dx: Vec2, dy: Vec2, em: f32) -> Vec2 {
    let area = (dx.x * dy.y - dx.y * dy.x).abs().max(ROOT_EPSILON);
    em * Vec2::new(
        Vec2::new(dy.y, dx.y).length(),
        Vec2::new(dy.x, dx.x).length(),
    ) / area
}

/// WGSL `smoothstep`.
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn curve_distance(point: Vec2, curve: CurveRecord) -> (f32, Vec2) {
    exact_quadratic_distance(
        curve,
        point,
        xy(curve.start_delta),
        zw(curve.start_delta),
        xy(curve.curve_end),
        zw(curve.curve_end),
    )
}

fn curve_bounds_distance_sq(point: Vec2, curve: CurveRecord) -> f32 {
    let nearest = point.clamp(xy(curve.bounds), zw(curve.bounds));
    (point - nearest).length_squared()
}

fn point_line_closest(point: Vec2, start: Vec2, end: Vec2) -> Vec2 {
    let edge = end - start;
    let len_sq = edge.length_squared().max(ROOT_EPSILON);
    let t = ((point - start).dot(edge) / len_sq).clamp(0.0, 1.0);
    start + edge * t
}

fn exact_quadratic_distance(
    curve: CurveRecord,
    point: Vec2,
    start: Vec2,
    control_delta: Vec2,
    curve_delta: Vec2,
    end: Vec2,
) -> (f32, Vec2) {
    let pv = point - start;
    let mut best_sq = pv.length_squared();
    let mut best_closest = start;
    let end_sq = (end - point).length_squared();
    if end_sq < best_sq {
        best_sq = end_sq;
        best_closest = end;
    }

    let inv = curve.solver.z;
    if inv > 0.0 {
        let roots = solve_cubic_normed(
            curve.solver.x,
            curve.solver.y - curve_delta.dot(pv) * inv,
            -control_delta.dot(pv) * inv,
        );
        for &t in &roots {
            if (0.0..=1.0).contains(&t) {
                let closest = start + control_delta * (2.0 * t) + curve_delta * (t * t);
                let dist_sq = (closest - point).length_squared();
                if dist_sq < best_sq {
                    best_sq = dist_sq;
                    best_closest = closest;
                }
            }
        }
    } else {
        let closest = point_line_closest(point, start, end);
        let dist_sq = (closest - point).length_squared();
        if dist_sq < best_sq {
            best_sq = dist_sq;
            best_closest = closest;
        }
    }
    (best_sq, best_closest)
}

fn cbrt_signed(x: f32) -> f32 {
    if x < 0.0 {
        -(-x).powf(1.0 / 3.0)
    } else {
        x.powf(1.0 / 3.0)
    }
}

/// Returns 1 or 3 valid roots; unused slots are NaN (filtered by the [0,1] gate).
/// Solves the monic cubic `t³ + quadratic·t² + linear·t + constant = 0`.
fn solve_cubic_normed(quadratic: f32, linear: f32, constant: f32) -> [f32; 3] {
    let quadratic_sq = quadratic * quadratic;
    let quad_reduced = (1.0 / 9.0) * (quadratic_sq - 3.0 * linear);
    let cubic_reduced =
        (1.0 / 54.0) * (quadratic * (2.0 * quadratic_sq - 9.0 * linear) + 27.0 * constant);
    let cubic_reduced_sq = cubic_reduced * cubic_reduced;
    let quad_reduced_cubed = quad_reduced * quad_reduced * quad_reduced;
    let root_shift = quadratic * (1.0 / 3.0);
    if cubic_reduced_sq < quad_reduced_cubed {
        let cos_argument = (cubic_reduced / quad_reduced_cubed.sqrt()).clamp(-1.0, 1.0);
        let theta = cos_argument.acos();
        let trig_scale = -2.0 * quad_reduced.sqrt();
        let cos_t3 = (theta / 3.0).cos();
        let sin_t3 = (theta / 3.0).sin();
        [
            trig_scale * cos_t3 - root_shift,
            trig_scale * (-0.5 * cos_t3 - SQRT_3_OVER_2 * sin_t3) - root_shift,
            trig_scale * (-0.5 * cos_t3 + SQRT_3_OVER_2 * sin_t3) - root_shift,
        ]
    } else {
        let sign = if cubic_reduced < 0.0 { -1.0 } else { 1.0 };
        let cube_root = sign
            * cbrt_signed(cubic_reduced.abs() + (cubic_reduced_sq - quad_reduced_cubed).sqrt());
        let paired_root = if cube_root == 0.0 {
            0.0
        } else {
            quad_reduced / cube_root
        };
        [(cube_root + paired_root) - root_shift, f32::NAN, f32::NAN]
    }
}

fn winding_for_t(curve: CurveRecord, point: Vec2, t: f32) -> i32 {
    let dy = 2.0 * (curve.start_delta.w + curve.curve_end.y * t);
    if dy.abs() < ROOT_EPSILON {
        return 0;
    }
    // Half-open in y, not t: upward crossings count on t ∈ [0, 1), downward
    // on t ∈ (0, 1], so a ray exactly through a segment join sees both
    // adjoining segments agree (the shader's grazing-row parity rule).
    let upward = dy > 0.0;
    if upward && !(0.0..1.0).contains(&t) {
        return 0;
    }
    if !upward && (t <= 0.0 || t > 1.0) {
        return 0;
    }
    let curve_x = curve.start_delta.x + 2.0 * curve.start_delta.z * t + curve.curve_end.x * t * t;
    if curve_x <= point.x {
        return 0;
    }
    if upward { 1 } else { -1 }
}

fn curve_winding(curve: CurveRecord, point: Vec2) -> i32 {
    let a = curve.curve_end.y;
    let b = 2.0 * curve.start_delta.w;
    let c = curve.start_delta.y - point.y;
    if a.abs() < ROOT_EPSILON {
        if b.abs() < ROOT_EPSILON {
            return 0;
        }
        return winding_for_t(curve, point, -c / b);
    }
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 {
        return 0;
    }
    let root = discriminant.sqrt();
    winding_for_t(curve, point, (-b - root) / (2.0 * a))
        + winding_for_t(curve, point, (-b + root) / (2.0 * a))
}

// ---- ground truth (independent of bands; full segment scan) ----------------

struct GroundTruth {
    segments: Vec<QuadraticSegment>,
}

impl GroundTruth {
    /// Global non-zero winding via the same crossing rule, over all segments.
    fn inside(&self, point: Vec2) -> bool {
        let mut winding = 0;
        for segment in &self.segments {
            winding += curve_winding(CurveRecord::from(segment), point);
        }
        winding != 0
    }

    /// True signed distance + outward unit normal at the nearest point.
    /// Synthetic glyph is all line segments, so nearest-point is exact here.
    fn signed_distance_and_normal(&self, point: Vec2) -> (f32, Vec2) {
        let mut best_sq = f32::MAX;
        let mut nearest = point;
        for segment in &self.segments {
            let edge = segment.end - segment.start;
            let len_sq = edge.length_squared().max(ROOT_EPSILON);
            let t = ((point - segment.start).dot(edge) / len_sq).clamp(0.0, 1.0);
            let foot = segment.start + edge * t;
            let d_sq = (point - foot).length_squared();
            if d_sq < best_sq {
                best_sq = d_sq;
                nearest = foot;
            }
        }
        let distance = best_sq.sqrt();
        let inside = self.inside(point);
        let outward = point - nearest;
        let normal = if outward.length() > ROOT_EPSILON {
            outward.normalize()
        } else {
            Vec2::new(1.0, 0.0)
        };
        (if inside { -distance } else { distance }, normal)
    }

    /// Reference coverage: fraction of the footprint parallelogram inside the
    /// fill, by stratified supersampling. `point + s*dx + t*dy`, s,t in [-.5,.5].
    fn coverage(&self, point: Vec2, dx: Vec2, dy: Vec2, n: u32) -> f32 {
        let mut inside = 0u32;
        for i in 0..n {
            for j in 0..n {
                let s = (i as f32 + 0.5) / n as f32 - 0.5;
                let t = (j as f32 + 0.5) / n as f32 - 0.5;
                if self.inside(point + s * dx + t * dy) {
                    inside += 1;
                }
            }
        }
        inside as f32 / (n * n) as f32
    }

    fn signed_distance(&self, point: Vec2) -> f32 { self.signed_distance_and_normal(point).0 }

    /// Footprint extent along the silhouette normal: the band a straight-edge
    /// model SHOULD use (L1 projection of the two footprint basis vectors).
    fn exact_band(&self, point: Vec2, dx: Vec2, dy: Vec2) -> f32 {
        let (_, normal) = self.signed_distance_and_normal(point);
        (normal.dot(dx)).abs() + (normal.dot(dy)).abs()
    }
}

// ---- synthetic glyph -------------------------------------------------------

fn line(start: Vec2, end: Vec2) -> QuadraticSegment {
    QuadraticSegment {
        start,
        control: start.midpoint(end),
        end,
    }
}

/// A sharp upward triangle: one acute convex corner at the apex.
fn sharp_corner_glyph() -> (Glyph, Vec<QuadraticSegment>) {
    let apex = Vec2::new(500.0, 700.0);
    let right = Vec2::new(580.0, 0.0);
    let left = Vec2::new(420.0, 0.0);
    let segments = vec![line(apex, right), line(right, left), line(left, apex)];
    let glyph = Glyph {
        character: '^',
        id:        0,
        bounds:    Bounds {
            min: Vec2::new(420.0, 0.0),
            max: Vec2::new(580.0, 700.0),
        },
        contours:  vec![Contour {
            segments:             segments.clone(),
            minimum_feature_size: 0.0,
            fade_exponent:        0.0,
            role:                 ContourRole::Ink,
        }],
    };
    (glyph, segments)
}

/// Anisotropic grazing footprint: long axis at `angle_deg`, ratio `aniso`,
/// base scale `px` design-units per head-on screen pixel.
fn footprint(angle_deg: f32, aniso: f32, px: f32) -> (Vec2, Vec2) {
    let a = angle_deg.to_radians();
    let long = aniso * px * Vec2::new(a.cos(), a.sin());
    let short = px * Vec2::new(-a.sin(), a.cos());
    (long, short)
}

// ---- test harness ----------------------------------------------------------

fn build() -> (Probe, GroundTruth) {
    let (glyph, segments) = sharp_corner_glyph();
    let packed = super::build_packed_glyph(glyph, DEFAULT_BAND_COUNT);
    let band_count = (packed.bands().len() / 2) as u32;
    let probe = Probe {
        record:           PackedPathRecord::new(
            packed.bounds(),
            0,
            band_count,
            band_count,
            band_count,
            0.0,
        ),
        curves:           packed.curves().to_vec(),
        bands:            packed.bands().to_vec(),
        neighbor_witness: NeighborWitness::NearestCurve,
        distance_walk:    DistanceWalk::FullWindow,
    };
    let gt = GroundTruth { segments };
    (probe, gt)
}

struct CornerSample {
    gt:          f32,
    single:      f32,
    super4:      f32,
    fix_b:       f32,
    model_cause: f32,
}

/// Scans the glyph bounds (plus footprint margin) and returns the metrics at the
/// pixel where the single-sample band over-covers ground truth the most — the
/// corner where the wing forms.
fn worst_overcoverage(probe: &Probe, gt: &GroundTruth, dx: Vec2, dy: Vec2) -> CornerSample {
    let bmin = probe.bounds_min();
    let bmax = bmin + probe.bounds_size();
    let margin = 2.0 * (dx.length() + dy.length());
    let x0 = bmin.x - margin;
    let x1 = bmax.x + margin;
    let y0 = bmin.y - margin;
    let y1 = bmax.y + margin;
    let cols = 80usize;
    let rows = 40usize;

    let mut best = CornerSample {
        gt:          0.0,
        single:      0.0,
        super4:      0.0,
        fix_b:       0.0,
        model_cause: 0.0,
    };
    let mut max_over = f32::MIN;
    for row in 0..rows {
        let y = y1 + (y0 - y1) * (row as f32 + 0.5) / rows as f32;
        for col in 0..cols {
            let x = x0 + (x1 - x0) * (col as f32 + 0.5) / cols as f32;
            let point = Vec2::new(x, y);
            let reference = gt.coverage(point, dx, dy, GT_SAMPLES);
            let (single, super4) = probe.aa_band_coverage(point, dx, dy);
            if single - reference > max_over {
                max_over = single - reference;
                let sd_true = gt.signed_distance(point);
                let band_true = gt.exact_band(point, dx, dy);
                best = CornerSample {
                    gt: reference,
                    single,
                    super4,
                    fix_b: probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT),
                    model_cause: band_coverage(sd_true, band_true),
                };
            }
        }
    }
    best
}

/// A single coverage sample over-covers the sharp convex corner under a grazing
/// footprint, and the over-coverage is inherent to the single-sample model: it
/// persists even when fed exact distance and exact band.
#[test]
fn single_sample_overcovers_convex_corner() {
    let (probe, gt) = build();
    for angle in GRAZING_ANGLES {
        let (dx, dy) = footprint(angle, ANISO, PX);
        let s = worst_overcoverage(&probe, &gt, dx, dy);
        assert!(
            s.single - s.gt >= WING_MIN_OVERCOVERAGE,
            "angle {angle}: single-sample over-coverage {:.3} (single {:.3}, truth {:.3}) below {WING_MIN_OVERCOVERAGE}",
            s.single - s.gt,
            s.single,
            s.gt,
        );
        assert!(
            s.model_cause - s.gt >= MODEL_CAUSE_MIN_OVERCOVERAGE,
            "angle {angle}: even exact distance+band over-covers by {:.3}; the single-sample model is the cause",
            s.model_cause - s.gt,
        );
    }
}

/// The anisotropic stride brings corner coverage back to ground truth, and beats
/// a fixed 4-tap supersample — the data behind striding along the foreshortened
/// axis rather than sampling a fixed sub-pixel grid.
#[test]
fn anisotropic_stride_beats_supersample_at_corner() {
    let (probe, gt) = build();
    for angle in GRAZING_ANGLES {
        let (dx, dy) = footprint(angle, ANISO, PX);
        let s = worst_overcoverage(&probe, &gt, dx, dy);
        let fix_error = (s.fix_b - s.gt).abs();
        assert!(
            fix_error <= FIX_MAX_ERROR,
            "angle {angle}: stride fix off ground truth by {fix_error:.3} (fix {:.3}, truth {:.3})",
            s.fix_b,
            s.gt,
        );
        let super4_over = s.super4 - s.gt;
        assert!(
            super4_over >= SUPER4_MIN_OVERCOVERAGE,
            "angle {angle}: fixed 4-tap supersample over-covers only {super4_over:.3}; expected it to stay well over ground truth at the corner",
        );
        assert!(
            super4_over - fix_error >= FIX_IMPROVEMENT_OVER_SUPER4,
            "angle {angle}: stride fix should beat 4-tap by >= {FIX_IMPROVEMENT_OVER_SUPER4} (4-tap over {super4_over:.3}, fix error {fix_error:.3})",
        );
    }
}

/// The stride tracks ground truth across a straight edge — it does not steepen
/// the ramp into aliasing the way a naive `full_band / N` stride would.
#[test]
fn stride_does_not_alias_straight_edge() {
    let (probe, gt) = build();
    // Horizontal grazing across the triangle's base edge; the monotonic ramp
    // region only (the band-boundary row has a known signed-distance reach spike).
    let (dx, dy) = footprint(0.0, 4.0, PX);
    let x = 500.0;
    for k in 0..=12 {
        let y = -7.5 + 12.5 * (k as f32) / 12.0;
        let point = Vec2::new(x, y);
        let reference = gt.coverage(point, dx, dy, GT_SAMPLES);
        let fix = probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT);
        assert!(
            (fix - reference).abs() <= EDGE_FIX_MAX_ERROR,
            "y {y:.1}: stride fix {fix:.3} should track straight-edge ground truth {reference:.3} within {EDGE_FIX_MAX_ERROR}",
        );
    }
}

/// CPU mirror of the line branch (single lane). `dil_mode`: 0 = no dilation,
/// 1 = dilation resized from each strided sample's own normal, 2 = dilation
/// sized ONCE from the center fragment's normal and reused across the stride.
/// Returns coverage.
fn line_cov(
    gt: &GroundTruth,
    point: Vec2,
    dx: Vec2,
    dy: Vec2,
    min_feature: f32,
    hairline_min_px: f32,
    dil_mode: u32,
) -> f32 {
    let x_span_len = dx.length();
    let y_span_len = dy.length();
    let (major, minor, major_len, minor_len) = if x_span_len >= y_span_len {
        (dx, dy, x_span_len, y_span_len.max(ROOT_EPSILON))
    } else {
        (dy, dx, y_span_len, x_span_len.max(ROOT_EPSILON))
    };
    let n_samp = (major_len / minor_len)
        .ceil()
        .clamp(1.0, MAX_ANISO_SAMPLES as f32);
    let inv = 1.0 / n_samp;
    let count = n_samp as u32;
    let dilation_of = |normal: Vec2| {
        let band_full = Vec2::new(normal.dot(dx), normal.dot(dy))
            .length()
            .max(ROOT_EPSILON);
        ((hairline_min_px * band_full - min_feature) * 0.5).max(0.0)
    };
    let center_dilation = dilation_of(gt.signed_distance_and_normal(point).1);
    let mut sum = 0.0;
    for i in 0..count {
        let s = (i as f32 + 0.5) * inv - 0.5;
        let (sd, normal) = gt.signed_distance_and_normal(point + s * major);
        let band_strided = Vec2::new(normal.dot(minor), normal.dot(major) * inv)
            .length()
            .max(ROOT_EPSILON);
        let dilation = match dil_mode {
            1 => dilation_of(normal),
            2 => center_dilation,
            _ => 0.0,
        };
        sum += (0.5 - (sd - dilation) / band_strided).clamp(0.0, 1.0);
    }
    sum * inv
}

/// Wing reach: farthest exterior fragment (ground-truth coverage ~0) still
/// covered above 0.3, in screen pixels from the silhouette, for the given
/// dilation mode.
fn corner_wing_reach(gt: &GroundTruth, dx: Vec2, dy: Vec2, mode: u32) -> f32 {
    let hairline_min_px = 1.5f32;
    let min_feature = 8.0f32;
    let margin = 6.0 * (dx.length() + dy.length());
    let bmin = Vec2::new(420.0 - margin, -margin);
    let bmax = Vec2::new(580.0 + margin, 700.0 + margin);
    let (cols, rows) = (120usize, 120usize);
    let mut max_reach = 0.0f32;
    for r in 0..rows {
        let y = bmin.y + (bmax.y - bmin.y) * (r as f32 + 0.5) / rows as f32;
        for c in 0..cols {
            let x = bmin.x + (bmax.x - bmin.x) * (c as f32 + 0.5) / cols as f32;
            let p = Vec2::new(x, y);
            if gt.coverage(p, dx, dy, GT_SAMPLES) > 0.05 {
                continue;
            }
            if line_cov(gt, p, dx, dy, min_feature, hairline_min_px, mode) > 0.3 {
                let (sd, normal) = gt.signed_distance_and_normal(p);
                let band_full = Vec2::new(normal.dot(dx), normal.dot(dy))
                    .length()
                    .max(ROOT_EPSILON);
                max_reach = max_reach.max(sd.abs() / band_full);
            }
        }
    }
    max_reach
}

/// The convex-corner wing on the line branch is the hairline dilation, and
/// sizing it once from the center fragment (the shipping path, mode 2) bounds it
/// to the hairline corner cap instead of letting the stride smear a
/// grazing-inflated per-sample cap (mode 1) into a multi-pixel wing that grows
/// with grazing. Mode 0 (no dilation) confirms the band model carries no
/// over-cover of its own.
#[test]
#[ignore = "slow coverage diagnostic; run when changing analytic line hairline/corner math"]
fn center_dilation_bounds_corner_wing() {
    let (_, segments) = sharp_corner_glyph();
    let gt = GroundTruth { segments };
    for &aniso in &[12.0f32, 24.0, 40.0] {
        for &angle in &[75.0f32, 85.0] {
            let (dx, dy) = footprint(angle, aniso, PX);
            let per_sample = corner_wing_reach(&gt, dx, dy, 1);
            let center = corner_wing_reach(&gt, dx, dy, 2);
            let none = corner_wing_reach(&gt, dx, dy, 0);
            assert!(
                none < 0.05,
                "aniso {aniso} angle {angle}: band model over-covers without dilation by {none:.2}px",
            );
            assert!(
                center <= CORNER_WING_MAX_REACH,
                "aniso {aniso} angle {angle}: center-dilation wing reach {center:.2}px exceeds {CORNER_WING_MAX_REACH}px (per-sample was {per_sample:.2}px)",
            );
            assert!(
                per_sample > center + 0.5,
                "aniso {aniso} angle {angle}: per-sample reach {per_sample:.2}px should exceed center {center:.2}px (the wing the fix removes)",
            );
        }
    }
}

/// Tripwire: hashes `analytic_path.wesl` and fails when it changes. The [`Probe`]
/// above mirrors the shader's coverage math by hand; this flags that the shader
/// changed so the mirror gets re-checked. It cannot tell whether the change was
/// correct — the shader runs on the GPU. On failure, re-verify [`Probe`], then
/// set `EXPECTED_SHADER_FNV1A` to the printed value.
#[test]
fn shader_mirror_matches_wesl() {
    const SHADER: &str = include_str!("../../../render/analytic_paths/analytic_path.wesl");
    // The edge-on fade scales glyph coverage after the mirrored math. The
    // probe models a face-on view, where that fade is 1.
    // Probe mirrors the full Y window and the two centre bands for tiny text.
    const EXPECTED_SHADER_FNV1A: u64 = 0xcb2f_8268_79bb_cbdd;
    let actual = fnv1a_64(SHADER.as_bytes());
    assert_eq!(
        actual,
        EXPECTED_SHADER_FNV1A,
        "shader has changed, make sure to update this test to match the new logic (new hash 0x{:04x}_{:04x}_{:04x}_{:04x})",
        actual >> 48,
        (actual >> 32) & 0xffff,
        (actual >> 16) & 0xffff,
        actual & 0xffff,
    );
}

#[test]
fn shadow_prepass_discards_small_zero_island_and_keeps_large_dot() -> TestResult {
    let shader = include_str!("../../../render/analytic_paths/analytic_path.wesl");
    let (_, prepass) = shader
        .split_once("@if(PREPASS_PIPELINE) {\n@fragment")
        .ok_or("analytic WESL keeps a prepass fragment")?;
    let (prepass, _) = prepass
        .split_once("@if(!PREPASS_PIPELINE) {\n@fragment")
        .ok_or("the forward fragment follows the prepass fragment")?;
    assert!(prepass.contains("let fade = contour_fade_factor("));
    assert!(prepass.contains("if fade <= threshold {\n            discard;"));

    let dot = Vec2::splat(0.12);
    let small = contour_fade_factor(0.0, 0.0, 0.0, dot, Vec2::splat(6.0), 1);
    let large = contour_fade_factor(0.0, 0.0, 0.0, dot, Vec2::splat(12.0), 1);
    assert_eq!(small, 0.0, "six-pixel dot cannot enter a shadow texel");
    assert_eq!(large, 1.0, "twelve-pixel dot fills its shadow texel");
    Ok(())
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

// ---- panel-line tick scale probe -------------------------------------------

/// Builds a probe for an axis-aligned rectangle outline with the given design
/// size, packed exactly like a panel-line tick. `minimum_feature_size > 0` marks the
/// rectangle as a hairline-dilating stroke of that design width (the panel
/// line path); `0.0` packs it like a text glyph.
fn rectangle_probe(size: Vec2, band_count: usize, minimum_feature_size: f32) -> Probe {
    rectangle_probe_with_fade(size, band_count, minimum_feature_size, 0.0)
}

/// `rectangle_probe` with a per-contour fade exponent (the panel-line fade
/// path: every curve carries its contour's resolved exponent).
fn rectangle_probe_with_fade(
    size: Vec2,
    band_count: usize,
    minimum_feature_size: f32,
    fade_exponent: f32,
) -> Probe {
    let contour = rectangle_contour(Vec2::ZERO, size, minimum_feature_size, fade_exponent);
    build_contour_probe(size, band_count, contour)
}

fn build_contour_probe(size: Vec2, band_count: usize, contour: Contour) -> Probe {
    let minimum_feature_size = contour.minimum_feature_size;
    let glyph = Glyph {
        character: '-',
        id:        0,
        bounds:    Bounds {
            min: Vec2::ZERO,
            max: size,
        },
        contours:  vec![contour],
    };
    let packed = super::build_packed_glyph(glyph, band_count);
    let band_count = (packed.bands().len() / 2) as u32;
    Probe {
        record:           PackedPathRecord::new(
            packed.bounds(),
            0,
            band_count,
            band_count,
            band_count,
            minimum_feature_size,
        ),
        curves:           packed.curves().to_vec(),
        bands:            packed.bands().to_vec(),
        neighbor_witness: NeighborWitness::NearestCurve,
        distance_walk:    DistanceWalk::FullWindow,
    }
}

#[allow(clippy::expect_used, reason = "the embedded H test fixture must exist")]
fn embedded_h_probe() -> Probe {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let face = ttf_parser::Face::parse(FONT, 0).expect("embedded mono face");
    let glyph_id = face.glyph_index('H').expect("embedded H glyph");
    let glyph =
        outline::load_glyph_by_id_from_face(FONT, 0, glyph_id.0, 'H').expect("embedded H outline");
    let packed = super::build_packed_glyph(glyph, DEFAULT_BAND_COUNT);
    let band_count = (packed.bands().len() / 2) as u32;
    Probe {
        record:           PackedPathRecord::new(
            packed.bounds(),
            0,
            band_count,
            band_count,
            band_count,
            0.0,
        ),
        curves:           packed.curves().to_vec(),
        bands:            packed.bands().to_vec(),
        neighbor_witness: NeighborWitness::NearestCurve,
        distance_walk:    DistanceWalk::FullWindow,
    }
}

struct PositionedProbe {
    probe:             Probe,
    old_x_bands_probe: Probe,
    origin_x:          f32,
    bounds:            Bounds,
    quad:              PathQuadRecord,
}

struct GlyphRunProbe {
    glyphs:    Vec<PositionedProbe>,
    word_gaps: Vec<(f32, f32)>,
    width:     f32,
    em:        f32,
}

#[allow(clippy::expect_used, reason = "the embedded run fixture must exist")]
fn embedded_run_probe(text: &str) -> GlyphRunProbe {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    embedded_run_probe_from_font(FONT, text)
}

#[test]
fn jetbrains_mono_figure_eight_crossbar_mid_is_382_design_units() {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let mid = runtime::font_figure_crossbar_mid(FONT, 0, 1000.0);
    assert_eq!(mid, 382.0, "figure eight crossbar midpoint: {mid}");
}

#[test]
#[allow(clippy::expect_used, reason = "the embedded mono fixture must exist")]
fn zero_dot_is_an_island_with_small_size_fade_thresholds() {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let face = ttf_parser::Face::parse(FONT, 0).expect("embedded mono face");
    let id = face.glyph_index('0').expect("zero glyph");
    let glyph = outline::load_glyph_by_id_from_face(FONT, 0, id.0, '0').expect("zero outline");
    assert_eq!(glyph.contours.len(), 3);
    let islands: Vec<_> = glyph
        .contours
        .iter()
        .filter_map(|contour| match contour.role {
            ContourRole::Ink => None,
            ContourRole::Island { extent_em } => Some((contour, extent_em)),
        })
        .collect();
    assert_eq!(islands.len(), 1, "zero needs one isolated dot");
    let (dot, extent_em) = islands[0];
    assert!(
        extent_em.max_element() * 8.0 <= 0.961,
        "dot at 8 px/em is {:.3}px",
        extent_em.max_element() * 8.0
    );
    assert!(
        extent_em.max_element() * 12.0 >= 1.20,
        "dot at 12 px/em is {:.3}px",
        extent_em.max_element() * 12.0
    );

    let (min, max) = dot.segments.iter().fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(min, max), segment| {
            (
                min.min(segment.start).min(segment.control).min(segment.end),
                max.max(segment.start).max(segment.control).max(segment.end),
            )
        },
    );
    let centre = min.midpoint(max);
    let run = embedded_run_probe("0");
    assert_eq!(run.glyphs[0].probe.record.has_island, 1);
    for (size, should_draw) in [
        (6.0_f32, false),
        (8.0, false),
        (8.5, false),
        (9.0, false),
        (10.0, true),
        (12.0, true),
    ] {
        let pixel = run.em / size;
        let coverage = run.glyphs[0].probe.aniso_shader_fix_with_floor(
            centre,
            Vec2::new(pixel, 0.0),
            Vec2::new(0.0, pixel),
            MAX_ANISO_SAMPLES_TEXT,
            run.em,
            true,
        );
        if should_draw {
            assert!(coverage > 0.5, "zero dot at {size} px/em: {coverage:.3}");
        } else {
            assert!(
                coverage < 0.26,
                "zero counter at {size} px/em: {coverage:.3}"
            );
        }
    }
}

#[test]
#[allow(clippy::expect_used, reason = "the embedded mono fixture must exist")]
fn large_counter_islands_keep_their_ink() {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let face = ttf_parser::Face::parse(FONT, 0).expect("embedded mono face");
    let theta = face.glyph_index('Θ').expect("theta glyph");
    let theta = outline::load_glyph_by_id_from_face(FONT, 0, theta.0, 'Θ').expect("theta outline");
    let islands: Vec<_> = theta
        .contours
        .iter()
        .filter_map(|contour| match contour.role {
            ContourRole::Ink => None,
            ContourRole::Island { extent_em } => Some(extent_em),
        })
        .collect();
    assert_eq!(islands.len(), 1, "theta bar is one isolated ink contour");
    assert!(
        islands[0].max_element() * 6.67 >= 1.2,
        "theta bar is only {:.2} px at 6.67 px/em",
        islands[0].max_element() * 6.67
    );

    // The @ inner a joins the outer stroke: its two contours contain no island.
    let at = face.glyph_index('@').expect("at-sign glyph");
    let at = outline::load_glyph_by_id_from_face(FONT, 0, at.0, '@').expect("at-sign outline");
    assert_eq!(at.contours.len(), 2);
    for contour in &at.contours {
        assert_eq!(contour.role, ContourRole::Ink);
    }
}

#[test]
fn narrow_island_fades_by_its_larger_projected_dimension() {
    let extent_em = Vec2::new(0.18, 0.06);
    let em = 1000.0;
    let foreshortened_x =
        projected_axis_pixels_per_em(Vec2::new(em / 4.0, 0.0), Vec2::new(0.0, em / 12.0), em);
    assert_eq!(foreshortened_x, Vec2::new(4.0, 12.0));
    assert_eq!(
        contour_fade_factor(0.0, 0.0, 0.0, extent_em, foreshortened_x, 1),
        0.0,
    );
    let resolved_x =
        projected_axis_pixels_per_em(Vec2::new(em / 8.0, 0.0), Vec2::new(0.0, em / 12.0), em);
    assert_eq!(
        contour_fade_factor(0.0, 0.0, 0.0, extent_em, resolved_x, 1),
        1.0,
    );
}

#[test]
fn eight_top_bar_has_inside_winding_and_upper_counter_has_outside_winding() {
    let run = embedded_run_probe("8");
    let probe = &run.glyphs[0].probe;
    let top_bar = probe.lane_winding_at(Vec2::new(300.0, 695.0));
    let hole = probe.lane_winding_at(Vec2::new(300.0, 540.0));
    assert_ne!(top_bar.0 + top_bar.1, 0);
    assert_eq!(hole.0 + hole.1, 0);
}

#[test]
fn six_pixel_eight_counter_centres_have_low_coverage_below_fitted_crossbar() {
    let run = embedded_run_probe("8");
    let probe = &run.glyphs[0].probe;
    let pixel = run.em / 6.0;
    let dx = Vec2::new(pixel, 0.0);
    let dy = Vec2::new(0.0, pixel);
    for y in [0.382 * run.em + pixel, 0.382 * run.em - pixel] {
        let point = Vec2::new(0.3 * run.em, y);
        let coverage =
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, run.em, true);
        assert!(
            coverage < 0.10,
            "counter at y={y} has {coverage:.3} coverage"
        );
    }
}

#[test]
#[allow(clippy::expect_used, reason = "the embedded mono fixture must exist")]
fn six_pixel_eights_keep_both_counter_pixels_light_at_column_edges() {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let run = embedded_run_probe("8");
    let glyph = &run.glyphs[0];
    let face = ttf_parser::Face::parse(FONT, 0).expect("embedded mono face");
    let id = face.glyph_index('8').expect("eight glyph");
    let outline = outline::load_glyph_by_id_from_face(FONT, 0, id.0, '8').expect("eight outline");
    let centre_x = outline
        .contours
        .iter()
        .map(|contour| {
            let (min, max) = contour.segments.iter().fold(
                (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
                |(min, max), segment| {
                    (
                        min.min(segment.start).min(segment.control).min(segment.end),
                        max.max(segment.start).max(segment.control).max(segment.end),
                    )
                },
            );
            (min.midpoint(max).y, min.midpoint(max).x)
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .expect("upper counter")
        .1;
    let mut failures = Vec::new();
    for pixels_per_em in [6.0_f32, 6.02] {
        for pitch in [0.0_f32, 0.18] {
            for tilt in [0.0_f32, 3.0] {
                let pixel = run.em / pixels_per_em;
                let dx = Vec2::new(pixel / tilt.to_radians().cos(), 0.0);
                let dy = Vec2::new(0.0, pixel / pitch.cos());
                for phase in [0.90_f32, 0.95, 0.99, 0.00, 0.05] {
                    let origin_phase = (centre_x / dx.x - phase).rem_euclid(1.0);
                    for y_phase in [0.0_f32, 0.25, 0.5, 0.75] {
                        let feature_y = glyph.probe.record.figure_crossbar_mid;
                        let shift_px = 0.5 - (feature_y / dy.y - y_phase).fract();
                        let mut lightest_pair = 1.0_f32;
                        let mut best = (0.0_f32, [1.0_f32; 2], Vec2::ZERO);
                        for column in -1..7 {
                            let x = (column as f32 + 0.5 + origin_phase) * dx.x;
                            if !(180.0..=430.0).contains(&x) {
                                continue;
                            }
                            let mut holes = [1.0_f32; 2];
                            let mut upper_point = Vec2::ZERO;
                            for row in -1..8 {
                                let point =
                                    Vec2::new(x, (row as f32 + 0.5 + y_phase - shift_px) * dy.y);
                                let hole = if (500.0..=580.0).contains(&point.y) {
                                    0
                                } else if (180.0..=260.0).contains(&point.y) {
                                    1
                                } else {
                                    continue;
                                };
                                let coverage = glyph.probe.aniso_shader_fix_with_floor(
                                    point,
                                    dx,
                                    dy,
                                    MAX_ANISO_SAMPLES_TEXT,
                                    run.em,
                                    true,
                                );
                                if hole == 0 && coverage < holes[0] {
                                    upper_point = point;
                                }
                                holes[hole] = holes[hole].min(coverage);
                            }
                            let pair = holes[0].max(holes[1]);
                            if pair < lightest_pair {
                                lightest_pair = pair;
                                best = (x, holes, upper_point);
                            }
                        }
                        // The fixture blends linear colors before sRGB output. With its
                        // dark fill and light ink, the displayed color midpoint is near
                        // 0.26 geometric coverage, not 0.5.
                        if lightest_pair >= 0.26 {
                            let left_edge = best.2 - 0.5 * dx;
                            let right_edge = best.2 + 0.5 * dx;
                            let edge_width = dx.length().max(dy.length()) * EDGE_FILTER_WIDTH;
                            let sample = glyph.probe.signed_distance_sample(
                                best.2,
                                edge_width * edge_width,
                                0.0,
                            );
                            let quarter_ink =
                                [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)]
                                    .into_iter()
                                    .filter(|(x, y)| {
                                        glyph.probe.winding_at(best.2 + *x * dx + *y * dy) != 0
                                    })
                                    .count();
                            failures.push(format!("{pixels_per_em} px/em pitch {pitch} tilt {tilt} centre x {centre_x:.1} x phase {phase} y phase {y_phase}: x {:.1} upper {:.3} lower {:.3}, point {:?}, winding {} edge L/R {}/{}, quarter ink {}, counter edge {}, outside {}", best.0, best.1[0], best.1[1], best.2, glyph.probe.winding_at(best.2), glyph.probe.winding_at(left_edge), glyph.probe.winding_at(right_edge), quarter_ink, sample.counter_edges.y, glyph.probe.outside_bounds(best.2)));
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "paired counter failures: {failures:?}");
}

#[test]
fn icon_distance_window_keeps_the_nearest_curve_across_a_band_boundary() -> TestResult {
    let (camera, _) = build_icon_probes(LucideIcon::Camera)?;
    // The upper window limit rounds below the band of the edge at y = 5.
    let rounded = build_contour_probe(
        Vec2::splat(30.0),
        DEFAULT_BAND_COUNT,
        rectangle_contour(Vec2::new(0.0, 5.0), Vec2::new(30.0, 25.0), 0.0, 0.0),
    );
    for (probe, point, radius) in [
        (
            &camera.probe,
            Vec2::new(546.875_1, 484.375),
            ICON_RADIUS_AT_32_PIXELS_PER_EM,
        ),
        (
            &camera.probe,
            Vec2::new(546.875_6, 484.374_88),
            ICON_RADIUS_AT_32_PIXELS_PER_EM,
        ),
        (
            &rounded,
            Vec2::new(15.0, -13.750_001),
            ICON_RADIUS_AT_64_PIXELS_PER_EM,
        ),
    ] {
        let reference = probe.curves.iter().fold(f32::INFINITY, |nearest, curve| {
            nearest.min(curve_distance(point, *curve).0)
        });
        let terms = probe.coverage_terms(point, radius.powi(2), 0.0);
        assert_eq!(
            terms.exempt.adjusted,
            reference.sqrt(),
            "distance window must retain the nearest curve at {point:?}",
        );
    }

    // Both Plus edges are 10 units away. Only the vertical edge gives
    // the true ink area for this wide pixel.
    let (plus, _) = build_icon_probes(LucideIcon::Plus)?;
    let coverage = plus.probe.aniso_shader_fix_with_floor(
        Vec2::splat(551.0),
        Vec2::X * WIDE_ICON_PIXEL.x,
        Vec2::Y * WIDE_ICON_PIXEL.y,
        MAX_ANISO_SAMPLES_TEXT,
        plus.probe.record.text_em_size,
        true,
    );
    let pixel_ink_share = 5.0 / WIDE_ICON_PIXEL.x;
    assert!(
        (coverage - pixel_ink_share).abs() <= ICON_DISTANCE_TOLERANCE,
        "the tie must keep the edge of the centre band, got coverage {coverage}",
    );
    Ok(())
}

fn build_icon_probes(icon: LucideIcon) -> Result<(PositionedProbe, Probe), &'static str> {
    let (text, _) = crate::Icon::new(icon).resolved_text_for_box(FontId(1), ICON_BOX_SIZE);
    let mut run = embedded_run_probe_from_font(ICON_FONT, &text);
    let mut glyph = run.glyphs.pop().ok_or("missing icon")?;
    // old_x_bands_probe keeps DistanceWalk::CentreBands and its vertical X edges.
    glyph.old_x_bands_probe.record = glyph.probe.record;
    glyph.old_x_bands_probe.neighbor_witness = glyph.probe.neighbor_witness;

    // One band per axis gives each band every curve in the packer's sort order.
    let face = ttf_parser::Face::parse(ICON_FONT, 0).map_err(|_| "invalid Lucide font")?;
    let character = text.chars().next().ok_or("empty icon text")?;
    let id = face.glyph_index(character).ok_or("missing Lucide glyph")?;
    let outline = outline::load_glyph_from_face(&face, id, character)
        .map_err(|_| "missing Lucide outline")?;
    let packed = super::build_packed_glyph(outline, 1);
    let reference = Probe {
        record:           PackedPathRecord {
            band_range: bevy::math::UVec4::new(0, 1, 1, 1),
            ..glyph.probe.record
        },
        curves:           packed.curves().to_vec(),
        bands:            packed.bands().to_vec(),
        neighbor_witness: glyph.probe.neighbor_witness,
        distance_walk:    DistanceWalk::FullWindow,
    };
    Ok((glyph, reference))
}

#[derive(Debug)]
struct IconDistanceLoss {
    icon:            LucideIcon,
    point:           Vec2,
    pixels_per_em:   f32,
    axis_ratio:      Vec2,
    nearest:         f32,
    found:           f32,
    error_px:        f32,
    coverage_change: f32,
}

enum IconDistanceResult {
    OutsideWindow,
    Matched,
    Lost(IconDistanceLoss),
}

fn find_icon_distance_loss(
    icon: LucideIcon,
    probe: &Probe,
    reference: &Probe,
    point: Vec2,
    pixels_per_em: f32,
    axis_ratio: Vec2,
) -> IconDistanceResult {
    let em = probe.record.text_em_size;
    let units_per_pixel = em / pixels_per_em;
    let radius = units_per_pixel * EDGE_FILTER_WIDTH;
    let radius_sq = radius * radius;
    let mut nearest_sq = f32::INFINITY;
    for curve in &reference.curves[..reference.bands[0].count.to_usize()] {
        if curve_bounds_distance_sq(point, *curve) <= nearest_sq.min(radius_sq) {
            nearest_sq = nearest_sq.min(curve_distance(point, *curve).0);
        }
    }
    if nearest_sq > radius_sq {
        return IconDistanceResult::OutsideWindow;
    }
    let nearest = nearest_sq.sqrt();
    let found = union_lane(&probe.coverage_terms(point, radius_sq, 0.0)).adjusted;
    // Ignore rounding within `ICON_DISTANCE_TOLERANCE` font units, at Lucide's
    // 1000 units per em.
    if found <= nearest + ICON_DISTANCE_TOLERANCE {
        return IconDistanceResult::Matched;
    }
    let dx = Vec2::X * units_per_pixel * axis_ratio.x;
    let dy = Vec2::Y * units_per_pixel * axis_ratio.y;
    let coverage = |path: &Probe| {
        path.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true)
    };
    // The shader saturates a missing distance at the search radius.
    IconDistanceResult::Lost(IconDistanceLoss {
        icon,
        point,
        pixels_per_em,
        axis_ratio,
        nearest,
        found,
        error_px: (found.min(radius) - nearest) / units_per_pixel,
        coverage_change: (coverage(probe) - coverage(reference)).abs(),
    })
}

fn sweep_icon(icon: LucideIcon, report: &mut String) -> Result<usize, &'static str> {
    let (glyph, reference) = build_icon_probes(icon)?;
    let probe = &glyph.probe;
    let em = probe.record.text_em_size;
    let mut losses = Vec::new();
    let mut tiny_losses = Vec::new();
    let count = probe.record.band_range.y.to_usize();
    for (size_index, pixels_per_em) in ICON_SWEEP_PIXELS_PER_EM.into_iter().enumerate() {
        let units = em / pixels_per_em;
        for boundary in 0..=count {
            // Stagger the grid across sizes so each boundary sees all three views.
            let ratio =
                ICON_SWEEP_AXIS_RATIOS[(boundary + size_index) % ICON_SWEEP_AXIS_RATIOS.len()];
            let pixel = ratio * units;
            let strength = text_small_size_strength(em, Vec2::X * pixel.x, Vec2::Y * pixel.y);
            let (search, failures) = match probe.select_distance_walk(strength) {
                DistanceWalk::FullWindow => (probe, &mut losses),
                DistanceWalk::CentreBands => (&glyph.old_x_bands_probe, &mut tiny_losses),
            };
            let margin = glyph
                .quad
                .vertex_text_margin(probe.record, pixel * (TEXT_LAYOUT_SIZE / em));
            let padding = -glyph.quad.uv_min * probe.bounds_size() + margin.margin_px * pixel;
            let lower = glyph.bounds.min - padding;
            let upper = glyph.bounds.max + padding;
            let edge = if boundary == count {
                glyph.bounds.max
            } else {
                Vec2::new(
                    probe.bands[count + boundary].range_min,
                    probe.bands[boundary].range_min,
                )
            };
            let phase = (boundary * BOUNDARY_STRIDE + size_index * SIZE_STRIDE) % (count + 1);
            let across = lower.lerp(upper, phase.to_f32() / count.to_f32());
            for offset in [-ICON_BOUNDARY_OFFSET, 0.0, ICON_BOUNDARY_OFFSET] {
                for point in [
                    Vec2::new(edge.x + offset, across.y),
                    Vec2::new(across.x, edge.y + offset),
                ] {
                    if let IconDistanceResult::Lost(loss) = find_icon_distance_loss(
                        icon,
                        search,
                        &reference,
                        point,
                        pixels_per_em,
                        ratio,
                    ) {
                        failures.push(loss);
                    }
                }
            }
        }
    }
    for (walk, failures) in [("full", &losses), ("tiny", &tiny_losses)] {
        if let Some(worst) = failures.iter().max_by(|a, b| {
            a.coverage_change
                .total_cmp(&b.coverage_change)
                .then(a.error_px.total_cmp(&b.error_px))
        }) {
            let maximum = failures
                .iter()
                .map(|loss| loss.error_px)
                .fold(0.0, f32::max);
            let found = if worst
                .found
                .total_cmp(&LaneTerms::default().adjusted)
                .is_eq()
            {
                "none".to_owned()
            } else {
                worst.found.to_string()
            };
            writeln!(
                report,
                "{:?} {walk} count={} max_error_px={maximum:.6} max_coverage_change={:.6} ppem={} axes={:?} point={:?} nearest={} found={found} error_px={:.6}",
                worst.icon, failures.len(), worst.coverage_change, worst.pixels_per_em,
                worst.axis_ratio, worst.point, worst.nearest, worst.error_px,
            )
            .map_err(|_| "The report did not accept a line.")?;
        }
    }
    Ok(losses.len())
}

#[test]
fn icon_distance_window_sweeps_panel_icons() -> TestResult {
    let mut report = String::new();
    let mut failures = 0;
    for icon in [
        LucideIcon::Play,
        LucideIcon::Eye,
        LucideIcon::Square,
        LucideIcon::Box,
        LucideIcon::Cross,
        LucideIcon::LayoutGrid,
        LucideIcon::Camera,
        LucideIcon::Monitor,
        LucideIcon::Search,
        LucideIcon::Image,
        LucideIcon::ScanEye,
        LucideIcon::Info,
        LucideIcon::ChevronDown,
        LucideIcon::ChevronUp,
        LucideIcon::Zap,
        LucideIcon::Pause,
        LucideIcon::StepForward,
        LucideIcon::RotateCcw,
        LucideIcon::SkipForward,
        LucideIcon::Plus,
        LucideIcon::Equal,
        LucideIcon::Settings,
        LucideIcon::Heart,
        LucideIcon::CircleCheck,
        LucideIcon::ArrowRight,
        LucideIcon::X,
        LucideIcon::Option,
        LucideIcon::ArrowBigUp,
        LucideIcon::Command,
    ] {
        failures += sweep_icon(icon, &mut report)?;
    }
    assert_eq!(failures, 0, "Icon distance losses\n{report}");
    Ok(())
}

#[test]
fn icon_distance_window_detects_a_removed_edge() -> TestResult {
    let icon = LucideIcon::Square;
    let (mut glyph, reference) = build_icon_probes(icon)?;
    let probe = &mut glyph.probe;
    let edge = probe
        .curves
        .iter()
        .max_by(|a, b| {
            let span = |curve: &CurveRecord| (zw(curve.bounds) - xy(curve.bounds)).length_squared();
            span(a).total_cmp(&span(b))
        })
        .copied()
        .ok_or("missing square edge")?;
    let point = (xy(edge.start_delta) + zw(edge.curve_end)) * 0.5;
    let compare =
        |path: &Probe| find_icon_distance_loss(icon, path, &reference, point, 32.0, Vec2::ONE);
    assert!(matches!(compare(probe), IconDistanceResult::Matched));
    for band in &mut probe.bands {
        let start = band.start.to_usize();
        let curves = &mut probe.curves[start..start + band.count.to_usize()];
        if let Some(index) = curves.iter().position(|curve| *curve == edge) {
            curves[index..].rotate_left(1);
            band.count -= 1;
        }
    }
    assert!(matches!(compare(probe), IconDistanceResult::Lost(_)));
    Ok(())
}

#[allow(clippy::expect_used, reason = "the embedded run fixture must exist")]
fn embedded_run_probe_from_font(font: &[u8], text: &str) -> GlyphRunProbe {
    let face = ttf_parser::Face::parse(font, 0).expect("embedded face");
    let mut glyphs = Vec::new();
    let mut word_gaps = Vec::new();
    let mut origin_x = 0.0;
    for character in text.chars() {
        let glyph_id = face.glyph_index(character).expect("embedded run glyph");
        let advance = f32::from(face.glyph_hor_advance(glyph_id).expect("glyph advance"));
        if character == ' ' {
            word_gaps.push((origin_x, origin_x + advance));
        } else {
            let glyph = outline::load_glyph_by_id_from_face(font, 0, glyph_id.0, character)
                .expect("embedded run outline");
            let bounds = glyph.bounds;
            let packed = super::build_packed_glyph(glyph, DEFAULT_BAND_COUNT);
            let band_count = (packed.bands().len() / 2) as u32;
            let probe = Probe {
                record:           PackedPathRecord::new(
                    packed.bounds(),
                    0,
                    band_count,
                    band_count,
                    band_count,
                    0.0,
                )
                .with_text_em_size(f32::from(face.units_per_em()))
                .with_figure_crossbar_mid(runtime::font_figure_crossbar_mid(
                    font,
                    0,
                    f32::from(face.units_per_em()),
                ))
                .with_has_island(
                    packed
                        .curves()
                        .iter()
                        .any(|curve| curve.island_extent_xy != 0),
                ),
                curves:           packed.curves().to_vec(),
                bands:            packed.bands().to_vec(),
                neighbor_witness: NeighborWitness::NearestCurve,
                distance_walk:    DistanceWalk::FullWindow,
            };
            let layout_scale = TEXT_LAYOUT_SIZE / f32::from(face.units_per_em());
            let instance = GlyphInstance::new_non_uniform(
                GlyphKey::with_preprocess_version(FontKey::new(1), glyph_id.0, 0),
                Vec2::new(origin_x * layout_scale, 0.0),
                bounds,
                Vec2::splat(layout_scale),
            );
            let extents = text::glyph_quad_extents(instance, 1.0, None)
                .expect("visible glyph should produce a quad");
            let quad = PathQuadRecord {
                rect_min:           Vec2::new(extents.left, extents.bottom),
                rect_size:          extents.rect_size,
                uv_min:             Vec2::new(extents.uv_left, extents.uv_top),
                uv_size:            extents.uv_size,
                box_uv_min:         Vec2::ZERO,
                box_uv_size:        Vec2::ONE,
                packed_path_index:  0,
                render_index:       0,
                box_uv_flip_x:      0,
                clip_edges:         extents.clip_edges,
                text_fit_mode:      TextFitMode::SmallGlyph.shader_value(),
                padding_before_fit: 0,
                text_fit_offset:    Vec2::ZERO,
            };
            let old_x_bands_probe = vertical_only_x_band_baseline_probe(&probe);
            glyphs.push(PositionedProbe {
                probe,
                old_x_bands_probe,
                origin_x,
                bounds,
                quad,
            });
        }
        origin_x += advance;
    }
    GlyphRunProbe {
        glyphs,
        word_gaps,
        width: origin_x,
        em: f32::from(face.units_per_em()),
    }
}

#[derive(Clone, Copy)]
struct RunCoveragePolicy {
    margin_px:        f32,
    analytic_floor:   bool,
    all_x_band_edges: bool,
    fixed_margin:     bool,
}

impl RunCoveragePolicy {
    const CURRENT: Self = Self {
        margin_px:        0.5,
        analytic_floor:   true,
        all_x_band_edges: true,
        fixed_margin:     false,
    };
    const BEFORE_PHASE: Self = Self {
        margin_px:        0.0,
        analytic_floor:   false,
        all_x_band_edges: false,
        fixed_margin:     false,
    };
    const BUGGY_VERTEX_UNITS: Self = Self {
        margin_px:        0.5,
        analytic_floor:   true,
        all_x_band_edges: true,
        fixed_margin:     true,
    };
}

#[derive(Default)]
struct RunCoverage {
    mean:                     f32,
    gap:                      f32,
    row_means:                Vec<f32>,
    punch_out_colored_pixels: usize,
}

fn vertical_only_x_band_baseline_probe(probe: &Probe) -> Probe {
    let mut curves = Vec::new();
    let mut bands = Vec::new();
    for (index, band) in probe.bands.iter().enumerate() {
        let start = curves.len() as u32;
        for offset in 0..band.count {
            let curve = probe.curves[(band.start + offset) as usize];
            let vertical = curve.bounds.w - curve.bounds.y > curve.bounds.z - curve.bounds.x;
            if index < probe.record.band_range.z as usize || vertical {
                curves.push(curve);
            }
        }
        bands.push(BandRecord {
            start,
            count: curves.len() as u32 - start,
            ..*band
        });
    }
    Probe {
        // This probe represents the renderer before small-text fitting and
        // before the island and x-tap coverage changes.
        record: PackedPathRecord {
            text_em_size: 0.0,
            has_island: 0,
            ..probe.record
        },
        curves,
        bands,
        neighbor_witness: NeighborWitness::FilterWidth,
        distance_walk: DistanceWalk::CentreBands,
    }
}

fn run_coverage(run: &GlyphRunProbe, pixels_per_em: f32, policy: RunCoveragePolicy) -> RunCoverage {
    let units_per_pixel = run.em / pixels_per_em;
    let dx = Vec2::new(units_per_pixel, 0.0);
    let dy = Vec2::new(0.0, units_per_pixel);
    let columns = (run.width / units_per_pixel).ceil() as usize;
    let rows = (run.em / units_per_pixel).ceil() as usize + 1;
    let mut result = RunCoverage::default();
    let mut gap_sum = 0.0;
    let mut gap_count = 0;
    for row in 0..rows {
        let mut row_sum = 0.0;
        for column in 0..columns {
            let point = Vec2::new(
                (column as f32 + 0.5) * units_per_pixel,
                (row as f32 + 0.5) * units_per_pixel - run.em * 0.2,
            );
            let mut clear = 1.0;
            let mut punch_out_alpha = 0.0_f32;
            for glyph in &run.glyphs {
                let projected_units_per_pixel = Vec2::splat(TEXT_LAYOUT_SIZE / pixels_per_em);
                let vertex = glyph
                    .quad
                    .vertex_text_margin(glyph.probe.record, projected_units_per_pixel);
                let margin_px = if policy.margin_px == 0.0 {
                    0.0
                } else if policy.fixed_margin {
                    policy.margin_px
                } else {
                    vertex.margin_px
                };
                let margin = margin_px * units_per_pixel;
                let local = point - Vec2::new(glyph.origin_x, 0.0);
                // glyph_quad_extents uses 16 design units of padding at unit scale.
                let rect_min = glyph.bounds.min - Vec2::splat(16.0 + margin);
                let rect_max = glyph.bounds.max + Vec2::splat(16.0 + margin);
                if local.cmpge(rect_min).all() && local.cmple(rect_max).all() {
                    let probe = if policy.all_x_band_edges {
                        &glyph.probe
                    } else {
                        &glyph.old_x_bands_probe
                    };
                    let coverage = probe.aniso_shader_fix_with_floor(
                        local,
                        dx,
                        dy,
                        MAX_ANISO_SAMPLES_TEXT,
                        run.em,
                        policy.analytic_floor,
                    );
                    clear *= 1.0 - coverage;
                    punch_out_alpha = punch_out_alpha.max(1.0 - coverage);
                }
            }
            result.punch_out_colored_pixels += usize::from(punch_out_alpha > 0.01);
            let coverage = 1.0 - clear;
            row_sum += coverage;
            if run
                .word_gaps
                .iter()
                .any(|&(start, end)| point.x >= start && point.x < end)
            {
                gap_sum += coverage;
                gap_count += 1;
            }
        }
        result.row_means.push(row_sum / columns as f32);
        result.mean += row_sum;
    }
    result.mean /= (rows * columns) as f32;
    result.gap = gap_sum / gap_count.max(1) as f32;
    result
}

/// An axis-aligned rectangle contour from `min` to `min + size` with the
/// given per-contour packing inputs.
fn rectangle_contour(
    min: Vec2,
    size: Vec2,
    minimum_feature_size: f32,
    fade_exponent: f32,
) -> Contour {
    let corners = [
        min,
        min + Vec2::new(size.x, 0.0),
        min + size,
        min + Vec2::new(0.0, size.y),
    ];
    Contour {
        segments: corners
            .iter()
            .copied()
            .zip(corners.iter().copied().cycle().skip(1))
            .take(corners.len())
            .map(|(start, end)| line(start, end))
            .collect(),
        minimum_feature_size,
        fade_exponent,
        role: ContourRole::Ink,
    }
}

/// A ruler tick packs to ~709x106 design units. With ~18 design units per
/// screen pixel, scan coverage across the long (top) edge and report the AA
/// ramp the shader would produce.
#[test]
fn tick_edge_coverage_ramps_instead_of_stepping() {
    let size = Vec2::new(709.0, 106.0);
    for band_count in [DEFAULT_BAND_COUNT, 1] {
        run_tick_scan(rectangle_probe(size, band_count, 0.0), size, band_count);
    }
}

fn run_tick_scan(probe: Probe, size: Vec2, band_count: usize) {
    let du_per_px = 18.0;
    let dx = Vec2::new(du_per_px, 0.0);
    let dy = Vec2::new(0.0, du_per_px);

    let x = size.x * 0.5;
    let mut distinct = std::collections::BTreeSet::new();
    println!(
        "bands={band_count}: scan across top edge y={} (du/px {du_per_px})",
        size.y
    );
    for step in -3..=3 {
        let y = (step as f32).mul_add(du_per_px * 0.5, size.y);
        let point = Vec2::new(x, y);
        let (single, super4) = probe.aa_band_coverage(point, dx, dy);
        let aniso = probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT);
        let edge_width_sq = (du_per_px * EDGE_FILTER_WIDTH).powi(2);
        let sd = probe.signed_distance(point, edge_width_sq, 0.0);
        println!("  y={y:8.2} sd={sd:8.2} single={single:.3} super4={super4:.3} aniso={aniso:.3}");
        distinct.insert((single * 1000.0) as i32);
    }
    assert!(
        distinct.iter().any(|&value| value > 100 && value < 900),
        "coverage across the edge should pass through intermediate values, got {distinct:?}"
    );
}

/// A horizontal crossbar split between two pixel rows must give both rows
/// their box-filtered share, even when forward signed-distance differences
/// collapse across the thin interior.
#[test]
fn subpixel_horizontal_bar_tracks_box_filter_in_both_band_paths() {
    let probe = rectangle_probe(Vec2::new(8.0, 0.4), DEFAULT_BAND_COUNT, 0.0);
    let dx = Vec2::new(2.0, 0.0);
    let dy = Vec2::Y;
    for phase_step in 1..=4 {
        let phase = phase_step as f32 * 0.1;
        for row in 0..=1 {
            let center_y = row as f32;
            let pixel_bottom = center_y - 0.5;
            let pixel_top = center_y + 0.5;
            let expected = (pixel_top.min(phase + 0.4) - pixel_bottom.max(phase)).max(0.0);
            let point = Vec2::new(4.0, center_y - phase);
            let (single, _) = probe.aa_band_coverage(point, dx, dy);
            let strided = probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT);
            for (path, actual) in [("single", single), ("strided", strided)] {
                assert!(
                    (actual - expected).abs() <= 0.08,
                    "{path} band at phase {phase:.1}, row {row}: {actual:.3} vs box {expected:.3}",
                );
                if expected >= 0.1 {
                    assert!(
                        actual > 0.05,
                        "{path} band dropped a crossbar row at phase {phase:.1}, row {row}",
                    );
                }
            }
        }
    }
}

#[test]
fn text_size_ramp_preserves_small_run_and_full_six_pixel_strokes() {
    let run = embedded_run_probe("H");
    let glyph = &run.glyphs[0];
    let dx = Vec2::new(2.0, 0.0);
    let dy = Vec2::Y;
    for (pixels_per_em, expected) in [
        (2.0, 0.0),
        (2.6, 0.0),
        (2.9, 0.0),
        (4.0, 0.55),
        (4.9, 1.0),
        (6.0, 1.0),
        (12.0, 1.0),
    ] {
        assert!((text_small_size_strength(pixels_per_em * 2.0, dx, dy) - expected).abs() < 1.0e-6);
        let vertex = glyph.quad.vertex_text_margin(
            glyph.probe.record,
            Vec2::splat(TEXT_LAYOUT_SIZE / pixels_per_em),
        );
        assert!((vertex.pixels_per_em - pixels_per_em).abs() < 1.0e-5);
        assert!((vertex.margin_px - 0.5 * expected).abs() < 1.0e-5);
    }
}

/// With the band floor and quad margin off, the `info  load scene ok` run's
/// mean/space coverage is 0.0887/0.0000 at 2.6 px/em and 0.1106/0.0000 at
/// 4 px/em. Each current measure may rise by at most 0.03.
#[test]
fn tiny_real_glyph_run_preserves_light_word_gaps() {
    let run = embedded_run_probe("info  load scene ok");
    for (pixels_per_em, expected_mean, expected_gap) in [(2.6, 0.0887, 0.0), (4.0, 0.1106, 0.0)] {
        let baseline = run_coverage(&run, pixels_per_em, RunCoveragePolicy::BEFORE_PHASE);
        let current = run_coverage(&run, pixels_per_em, RunCoveragePolicy::CURRENT);
        assert!((baseline.mean - expected_mean).abs() < 0.001);
        assert!((baseline.gap - expected_gap).abs() < 0.001);
        if pixels_per_em < TEXT_LOW_END_PX_PER_EM {
            assert_eq!(current.mean, baseline.mean);
            assert_eq!(current.row_means, baseline.row_means);
        }
        assert!(
            current.mean <= baseline.mean + 0.03,
            "{pixels_per_em} mean {:.4} vs {:.4}",
            current.mean,
            baseline.mean
        );
        assert!(
            current.gap <= baseline.gap + 0.03,
            "{pixels_per_em} gap {:.4} vs {:.4}",
            current.gap,
            baseline.gap
        );
    }
    let punch_out = embedded_run_probe("PunchOut");
    let before_phase = run_coverage(&punch_out, 1.5, RunCoveragePolicy::BEFORE_PHASE);
    let before_repair = run_coverage(&punch_out, 1.5, RunCoveragePolicy::BUGGY_VERTEX_UNITS);
    let repaired = run_coverage(&punch_out, 1.5, RunCoveragePolicy::CURRENT);
    println!(
        "PunchOut mirror at 1.5 px/em (>0.01 inverted coverage): pre-phase {}, before repair {}, after repair {} coloured pixels",
        before_phase.punch_out_colored_pixels,
        before_repair.punch_out_colored_pixels,
        repaired.punch_out_colored_pixels,
    );
}

/// At 6 px/em, real `JetBrains Mono` e, o, and 0 each keep a central pixel
/// within 0.08 coverage of the floor-off open patch (0.000 for each glyph).
/// Four quarter-pixel phases exercise the openings between aligned rows.
#[test]
fn real_glyph_counters_remain_open_at_six_pixels_per_em() {
    let run = embedded_run_probe("eo0");
    let units_per_pixel = run.em / 6.0;
    let dx = Vec2::new(units_per_pixel, 0.0);
    let dy = Vec2::new(0.0, units_per_pixel);
    for (glyph, character) in run.glyphs.iter().zip("eo0".chars()) {
        let size = glyph.bounds.max - glyph.bounds.min;
        for phase in [
            Vec2::ZERO,
            Vec2::new(0.25, 0.0),
            Vec2::new(0.0, 0.25),
            Vec2::splat(0.25),
        ] {
            let mut lightest_current = 1.0_f32;
            let mut matched_baseline = 1.0_f32;
            for y in 2..=6 {
                for x in 2..=6 {
                    let point = glyph.bounds.min
                        + size * Vec2::new(x as f32 / 8.0, y as f32 / 8.0)
                        + phase * units_per_pixel;
                    let baseline = glyph.old_x_bands_probe.aniso_shader_fix_with_floor(
                        point,
                        dx,
                        dy,
                        MAX_ANISO_SAMPLES_TEXT,
                        run.em,
                        false,
                    );
                    let current = glyph.probe.aniso_shader_fix_with_floor(
                        point,
                        dx,
                        dy,
                        MAX_ANISO_SAMPLES_TEXT,
                        run.em,
                        true,
                    );
                    if current < lightest_current {
                        lightest_current = current;
                        matched_baseline = baseline;
                    }
                }
            }
            assert!(
                matched_baseline < 0.5,
                "{character} has no open central patch"
            );
            assert!(
                lightest_current <= matched_baseline + 0.08,
                "{character} counter at phase {phase:?}: {lightest_current:.3} vs {matched_baseline:.3}",
            );
            assert!(
                lightest_current < 0.8,
                "{character} counter approaches stem coverage"
            );
        }
    }
}

fn glyph_pixel_is_in_expanded_quad(
    glyph: &PositionedProbe,
    em: f32,
    pixels_per_em: f32,
    point: Vec2,
) -> bool {
    let margin_px = glyph
        .quad
        .vertex_text_margin(
            glyph.probe.record,
            Vec2::splat(TEXT_LAYOUT_SIZE / pixels_per_em),
        )
        .margin_px;
    let padding = 16.0 + margin_px * em / pixels_per_em;
    let min = glyph.bounds.min - Vec2::splat(padding);
    let max = glyph.bounds.max + Vec2::splat(padding);
    point.cmpge(min).all() && point.cmple(max).all()
}

#[test]
fn six_pixel_eights_keep_analytic_counter_samples_open_after_vertical_fit() {
    for text in ["283", "8888", "806"] {
        let run = embedded_run_probe(text);
        for tilt_degrees in [0.0_f32, 3.0] {
            let pixel = run.em / 6.0;
            let dx = Vec2::new(pixel / tilt_degrees.to_radians().cos(), 0.0);
            let dy = Vec2::new(0.0, pixel);
            for x_phase in 0..8 {
                for y_phase in 0..8 {
                    for (index, glyph) in run.glyphs.iter().enumerate() {
                        if text.as_bytes()[index] != b'8' {
                            continue;
                        }
                        let x_phase = x_phase as f32 / 8.0;
                        let y_phase = y_phase as f32 / 8.0;
                        let local_x_phase = (x_phase - glyph.origin_x / dx.x).rem_euclid(1.0);
                        let feature_y = glyph.probe.record.figure_crossbar_mid;
                        let shift_px = 0.5 - (feature_y / pixel - y_phase).fract();
                        let mut counter_coverage = [1.0_f32; 2];
                        for row in -1..8 {
                            for column in -1..7 {
                                let point = Vec2::new(
                                    (column as f32 + 0.5 + local_x_phase) * dx.x,
                                    (row as f32 + 0.5 + y_phase - shift_px) * dy.y,
                                );
                                if !glyph_pixel_is_in_expanded_quad(glyph, run.em, 6.0, point)
                                    || !(180.0..=430.0).contains(&point.x)
                                {
                                    continue;
                                }
                                let counter = if (430.0..650.0).contains(&point.y) {
                                    Some(0)
                                } else if (130.0..350.0).contains(&point.y) {
                                    Some(1)
                                } else {
                                    None
                                };
                                if let Some(counter) = counter {
                                    let coverage = glyph.probe.aniso_shader_fix_with_floor(
                                        point,
                                        dx,
                                        dy,
                                        MAX_ANISO_SAMPLES_TEXT,
                                        run.em,
                                        true,
                                    );
                                    counter_coverage[counter] =
                                        counter_coverage[counter].min(coverage);
                                }
                            }
                        }
                        assert!(
                            counter_coverage
                                .into_iter()
                                .all(|coverage| coverage <= 0.65),
                            "{text} glyph {index} tilt {tilt_degrees} phase ({x_phase},{y_phase}): {counter_coverage:?}",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn small_m_gap_does_not_become_a_solid_ink_pixel() {
    let run = embedded_run_probe("m");
    let glyph = &run.glyphs[0];
    let pixel = run.em / 6.0;
    let point = Vec2::splat(1.625 * pixel);
    assert!(glyph_pixel_is_in_expanded_quad(glyph, run.em, 6.0, point));
    let dx = Vec2::new(pixel, 0.0);
    let dy = Vec2::new(0.0, pixel);
    let coverage = glyph.probe.aniso_shader_fix_with_floor(
        point,
        dx,
        dy,
        MAX_ANISO_SAMPLES_TEXT,
        run.em,
        true,
    );
    assert!(coverage < 0.9, "m gap reached solid coverage {coverage:.3}");
}

#[allow(
    clippy::expect_used,
    reason = "the embedded glyph fixture must have all three outlines"
)]
fn embedded_glyph_truth(character: char) -> GroundTruth {
    const FONT: &[u8] = include_bytes!("../../../../assets/fonts/JetBrainsMono-Regular.ttf");
    let face = ttf_parser::Face::parse(FONT, 0).expect("embedded mono face");
    let glyph_id = face.glyph_index(character).expect("embedded glyph");
    let glyph = outline::load_glyph_by_id_from_face(FONT, 0, glyph_id.0, character)
        .expect("embedded outline");
    GroundTruth {
        segments: glyph
            .contours
            .iter()
            .flat_map(|contour| contour.segments.iter().copied())
            .collect(),
    }
}

#[test]
fn small_dark_glyph_open_spaces_stay_close_to_pixel_area_reference() {
    let mut checked_open_pixels = 0;
    for character in ['m', '0', '4'] {
        let run = embedded_run_probe(&character.to_string());
        let glyph = &run.glyphs[0];
        let truth = embedded_glyph_truth(character);
        for pixels_per_em in 6..=9 {
            let pixel = run.em / pixels_per_em as f32;
            let dx = Vec2::new(pixel, 0.0);
            let dy = Vec2::new(0.0, pixel);
            for phase in [0.125, 0.75] {
                for row in 0..8 {
                    for col in 0..6 {
                        let point = Vec2::new(
                            (col as f32 + 0.5 + phase) * pixel,
                            (row as f32 + 0.5 + phase) * pixel,
                        );
                        let reference = truth.coverage(point, dx, dy, 32);
                        if !glyph_pixel_is_in_expanded_quad(
                            glyph,
                            run.em,
                            pixels_per_em as f32,
                            point,
                        ) || reference >= 0.45
                        {
                            continue;
                        }
                        let coverage = glyph.probe.aniso_shader_fix_with_floor(
                            point,
                            dx,
                            dy,
                            MAX_ANISO_SAMPLES_TEXT,
                            run.em,
                            true,
                        );
                        let old = glyph.probe.aniso_shader_fix_with_floor_strength(
                            point,
                            dx,
                            dy,
                            MAX_ANISO_SAMPLES_TEXT,
                            text_small_size_strength(run.em, dx, dy),
                        );
                        assert!(coverage <= old + 0.001);
                        assert!(
                            coverage <= reference + 0.18,
                            "{character} at {pixels_per_em} px/em phase {phase}, point {point:?}: coverage {coverage:.3}, area {reference:.3}"
                        );
                        checked_open_pixels += 1;
                    }
                }
            }
        }
    }
    assert!(
        checked_open_pixels > 0,
        "sampled glyphs must contain open pixels"
    );
}

/// With the band floor off, the 12 px/em H stem sums to 7.8586 over 49
/// quarter-pixel samples. The band floor adds 0.0069; allow at most 0.02.
#[test]
fn ordinary_size_real_stem_keeps_baseline_weight() {
    let probe = embedded_h_probe();
    let em = 1000.0;
    let pixel = em / 12.0;
    let dx = Vec2::new(pixel, 0.0);
    let dy = Vec2::new(0.0, pixel);
    let mut baseline = 0.0;
    let mut current = 0.0;
    for x in 0..=48 {
        let point = Vec2::new((x as f32 + 0.5) * pixel * 0.25, 700.0);
        baseline +=
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, false);
        current +=
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true);
    }
    assert!(
        current <= baseline + 0.02,
        "12 px/em stem weight {current:.3} vs {baseline:.3}"
    );
}

#[test]
fn edge_on_text_has_no_stem_growth_in_either_band_path() {
    let em = 1000.0;
    let probe = rectangle_probe(Vec2::new(400.0, 82.0), DEFAULT_BAND_COUNT, 0.0);
    let point = Vec2::new(200.0, 41.0);
    let short = em / 6.0;
    let long = 64.0 * short;
    let diagonal = std::f32::consts::FRAC_1_SQRT_2;
    for (dx, dy) in [
        (Vec2::new(short, 0.0), Vec2::new(0.0, long)),
        (
            Vec2::new(short * diagonal, long * diagonal),
            Vec2::new(-short * diagonal, long * diagonal),
        ),
    ] {
        assert_eq!(text_small_size_strength(em, dx, dy), 0.0);
        let (single, _) = probe.aa_band_coverage_with_floor(point, dx, dy, em, true);
        let (baseline_single, _) = probe.aa_band_coverage_with_floor(point, dx, dy, em, false);
        assert_eq!(single, baseline_single);
        let strided =
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true);
        let baseline_strided =
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, false);
        assert_eq!(strided, baseline_strided);
    }
}

#[test]
fn tiny_text_lines_keep_a_dark_pixel_row_between_them() {
    let em = 1000.0;
    let units_per_pixel = em / 2.5;
    let stroke = rectangle_probe(Vec2::new(400.0, 82.0), DEFAULT_BAND_COUNT, 0.0);
    let dx = Vec2::new(units_per_pixel, 0.0);
    let dy = Vec2::new(0.0, units_per_pixel);
    let line_center = Vec2::new(200.0, 41.0);
    let gap_center = Vec2::new(200.0, 82.0 + units_per_pixel * 0.5);
    let line =
        stroke.aniso_shader_fix_with_floor(line_center, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true);
    let gap =
        stroke.aniso_shader_fix_with_floor(gap_center, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true);
    assert!(gap * 2.0 < line * 0.5, "gap {gap:.3}, line {line:.3}");
}

#[test]
fn split_crossbar_reaches_both_pixel_rows() {
    let probe = rectangle_probe(Vec2::new(8.0, 0.4), DEFAULT_BAND_COUNT, 0.0);
    let dx = Vec2::new(2.0, 0.0);
    let dy = Vec2::Y;
    let em_size = 12.0;
    for row in 0..=1 {
        let point = Vec2::new(4.0, row as f32 - 0.3);
        let (single, _) = probe.aa_band_coverage_with_floor(point, dx, dy, em_size, true);
        let strided =
            probe.aniso_shader_fix_with_floor(point, dx, dy, MAX_ANISO_SAMPLES_TEXT, em_size, true);
        for (path, actual) in [("single", single), ("strided", strided)] {
            assert!(actual >= 0.18, "{path} band lost row {row}: {actual:.3}");
        }
    }
}

#[test]
fn embedded_h_crossbar_keeps_coverage_across_pixel_phases() {
    let probe = embedded_h_probe();
    let em = 1000.0;
    let mut tiny = embedded_h_probe();
    tiny.record.text_em_size = em;
    let pixel = Vec2::splat(em / 2.5);
    let terms = tiny.distance_terms(
        Vec2::splat(300.0),
        pixel,
        (pixel.x * EDGE_FILTER_WIDTH).powi(2),
        0.0,
    );
    assert_eq!(
        union_lane(&terms).adjusted,
        117.0,
        "tiny H must select the stem"
    );
    for pixels_per_em in [6.0, 16.0 + 2.0 / 3.0] {
        let units_per_pixel = em / pixels_per_em;
        let dx = Vec2::new(units_per_pixel, 0.0);
        let dy = Vec2::new(0.0, units_per_pixel);
        for phase_step in 0..=20 {
            let phase = phase_step as f32 / 20.0;
            let center = Vec2::new(300.0, 377.0 + phase * units_per_pixel);
            let above =
                probe.aniso_shader_fix_with_floor(center, dx, dy, MAX_ANISO_SAMPLES_TEXT, em, true);
            let below = probe.aniso_shader_fix_with_floor(
                center - dy,
                dx,
                dy,
                MAX_ANISO_SAMPLES_TEXT,
                em,
                true,
            );
            assert!(
                above.max(below) > 0.2,
                "H bar at {pixels_per_em} px/em, phase {phase:.2}: {above:.3}, {below:.3}"
            );
        }
    }
}

/// A ray exactly level with a rectangle's horizontal edge grazes both cap
/// corners. The half-open-in-y crossing rule must count neither cap; counting
/// half-open in t counts exactly one (one cap crosses at t=0, the other at
/// t=1), flipping every fragment on that row to inside — the ruler-tick
/// sparkle row.
#[test]
fn grazing_ray_through_edge_join_has_zero_winding() {
    let size = Vec2::new(709.0, 106.0);
    let probe = rectangle_probe(size, 1, 0.0);
    for y in [0.0, size.y] {
        let winding: i32 = probe
            .curves
            .iter()
            .copied()
            .map(|curve| curve_winding(curve, Vec2::new(-50.0, y)))
            .sum();
        assert_eq!(winding, 0, "grazing ray at y={y} must stay outside");
    }
    let interior: i32 = probe
        .curves
        .iter()
        .copied()
        .map(|curve| curve_winding(curve, size * 0.5))
        .sum();
    assert_ne!(interior, 0, "interior point must still wind");

    // Linear snapping moves the crossing beyond the original control bounds.
    let size = Vec2::new(1002.0, 16384.0);
    let mut contour = rectangle_contour(Vec2::ZERO, Vec2::new(1001.0, size.y), 0.0, 0.0);
    contour.segments[0] = line(Vec2::ZERO, Vec2::new(1000.0, 0.0));
    contour.segments[1] = QuadraticSegment {
        start:   Vec2::new(1000.0, 0.0),
        control: Vec2::new(1001.0, 8192.0),
        end:     Vec2::new(1001.0, size.y),
    };
    let snapped = build_contour_probe(size, DEFAULT_BAND_COUNT, contour);
    let terms = snapped.coverage_terms(Vec2::new(1001.25, 12288.0), 1.0, 0.0);
    assert_ne!(
        union_lane(&terms).winding,
        0,
        "the snapped edge must cross the ray"
    );
}

/// The panel-route ruler spine packs as a 96x48000 design-unit rectangle
/// (0.2mm x 100mm at 480000 du/m); the probe route packs the same world
/// geometry as 64000x128 and rotates it into place. Scan coverage at the
/// stroke center along the full length of both boxes at the on-screen scale
/// where the panel spine renders broken (~49 du/px for the panel box, ~66 for
/// the probe box) and report any along-length variation.
#[test]
fn spine_coverage_uniform_along_length_for_both_orientations() {
    let cases = [
        ("panel  96x48000", Vec2::new(96.0, 48000.0), 49.0, true),
        ("probe 64000x128", Vec2::new(64000.0, 128.0), 66.0, false),
    ];
    for (label, size, du_per_px, tall) in cases {
        let probe = rectangle_probe(size, 1, 0.0);
        let dx = Vec2::new(du_per_px, 0.0);
        let dy = Vec2::new(0.0, du_per_px);
        let long_extent = if tall { size.y } else { size.x };
        let mut min_cov = f32::MAX;
        let mut max_cov = f32::MIN;
        let mut worst_at = 0.0;
        for step in 0..=400 {
            let along = long_extent * (step as f32 + 0.5) / 401.0;
            let point = if tall {
                Vec2::new(size.x * 0.5, along)
            } else {
                Vec2::new(along, size.y * 0.5)
            };
            let (single, _) = probe.aa_band_coverage(point, dx, dy);
            let aniso = probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT);
            let cov = aniso.min(single);
            if cov < min_cov {
                min_cov = cov;
                worst_at = along;
            }
            max_cov = max_cov.max(cov);
        }
        println!(
            "{label}: stroke-center coverage min {min_cov:.3} (at {worst_at:.0}du) max {max_cov:.3}"
        );
        assert!(
            max_cov - min_cov < 0.05,
            "{label}: coverage varies {min_cov:.3}..{max_cov:.3} along the length (worst at {worst_at:.0}du)"
        );
    }
}

/// Atlas-format check: pack several paths the way `PathAtlas::rebuild` does
/// (global curve/band arrays, per-glyph offsets) and probe a tall spine glyph
/// through the GLOBAL arrays. Catches offset/format defects the single-glyph
/// probes cannot.
#[test]
fn atlas_packed_tall_spine_covers_full_length() {
    // Mimic the analytic_line_probe example's atlas: tick paths around the
    // spines so the spine records land at non-zero offsets.
    let mut sizes: Vec<Vec2> = Vec::new();
    for _ in 0..40 {
        sizes.push(Vec2::new(1920.0, 96.0));
    }
    for spine_h in [12000.0, 24000.0, 36000.0, 48000.0] {
        sizes.push(Vec2::new(96.0, spine_h));
        for _ in 0..10 {
            sizes.push(Vec2::new(1920.0, 96.0));
        }
    }

    let mut curves = Vec::new();
    let mut bands = Vec::new();
    let mut records = Vec::new();
    for size in &sizes {
        let corners = [
            Vec2::ZERO,
            Vec2::new(size.x, 0.0),
            *size,
            Vec2::new(0.0, size.y),
        ];
        let segments: Vec<QuadraticSegment> = corners
            .iter()
            .copied()
            .zip(corners.iter().copied().cycle().skip(1))
            .take(corners.len())
            .map(|(start, end)| line(start, end))
            .collect();
        let glyph = Glyph {
            character: '-',
            id:        0,
            bounds:    Bounds {
                min: Vec2::ZERO,
                max: *size,
            },
            contours:  vec![Contour {
                segments,
                minimum_feature_size: 0.0,
                fade_exponent: 0.0,
                role: ContourRole::Ink,
            }],
        };
        let packed: PackedPath = super::build_packed_glyph(glyph, 1);
        let curve_start = curves.len() as u32;
        let band_start = bands.len() as u32;
        let axis_band_count = (packed.bands().len() / 2) as u32;
        curves.extend_from_slice(packed.curves());
        bands.extend(packed.bands().iter().map(|band| BandRecord {
            start: band.start + curve_start,
            ..*band
        }));
        records.push(PackedPathRecord::new(
            packed.bounds(),
            band_start,
            axis_band_count,
            band_start + axis_band_count,
            axis_band_count,
            0.0,
        ));
    }

    for (index, size) in sizes.iter().enumerate() {
        if size.y < 10000.0 {
            continue;
        }
        let probe = Probe {
            record:           records[index],
            curves:           curves.clone(),
            bands:            bands.clone(),
            neighbor_witness: NeighborWitness::NearestCurve,
            distance_walk:    DistanceWalk::FullWindow,
        };
        let du_per_px = 49.0;
        let dx = Vec2::new(du_per_px, 0.0);
        let dy = Vec2::new(0.0, du_per_px);
        let mut min_cov = f32::MAX;
        let mut worst = 0.0;
        let margin = du_per_px * 2.0;
        for step in 0..=400 {
            let along = margin + (size.y - 2.0 * margin) * (step as f32) / 400.0;
            let point = Vec2::new(size.x * 0.5, along);
            let (single, _) = probe.aa_band_coverage(point, dx, dy);
            if single < min_cov {
                min_cov = single;
                worst = along;
            }
        }
        println!(
            "spine {}du at record {index}: min coverage {min_cov:.3} (at {worst:.0}du)",
            size.y
        );
        assert!(
            min_cov > 0.95,
            "spine {}du record {index}: coverage drops to {min_cov:.3} at {worst:.0}du",
            size.y,
        );
    }
}

/// Reproduction with the LIVE app's inexact design size (logged from the
/// uploaded atlas: 96 x 48000.082). Clean power-friendly sizes pass; the live
/// conversion produces sizes whose midpoint-control rounding can leave the
/// quadratic winding solver with a tiny non-zero `a` and catastrophic
/// cancellation in the root.
#[test]
fn live_inexact_spine_size_covers_full_length() {
    let size = Vec2::new(96.0, 48000.082);
    let probe = rectangle_probe(size, 1, 0.0);
    let du_per_px = 49.0;
    let dx = Vec2::new(du_per_px, 0.0);
    let dy = Vec2::new(0.0, du_per_px);
    let margin = du_per_px * 2.0;
    let mut failures = Vec::new();
    for step in 0..=400 {
        let along = margin + (size.y - 2.0 * margin) * (step as f32) / 400.0;
        let point = Vec2::new(size.x * 0.5, along);
        let (single, _) = probe.aa_band_coverage(point, dx, dy);
        if single < 0.95 {
            failures.push((along, single));
        }
    }
    if !failures.is_empty() {
        println!(
            "first failure at {:.1}du, last at {:.1}du, {} of 401 samples",
            failures[0].0,
            failures[failures.len() - 1].0,
            failures.len()
        );
    }
    assert!(
        failures.is_empty(),
        "coverage lost at {} samples, first at {:.1}du",
        failures.len(),
        failures[0].0,
    );
}

/// units.rs A4 ruler reproduction: spine 96x142560 du (0.2mm x 297mm at
/// 480000 du/m) scanned at ~51 du/px, and a 1mm tick 960x96 du (at 960000
/// du/m) scanned at ~103 du/px. The live render drops the mm ticks entirely
/// and renders the spine in patches at this scale.
#[test]
fn units_ruler_sizes_cover_at_screen_scale() {
    let cases = [
        ("spine 96x142560", Vec2::new(96.0, 142_560.0), 51.0, true),
        ("tick  960x96", Vec2::new(960.0, 96.0), 103.0, false),
    ];
    for (label, size, du_per_px, tall) in cases {
        let probe = rectangle_probe(size, 1, 0.0);
        let dx = Vec2::new(du_per_px, 0.0);
        let dy = Vec2::new(0.0, du_per_px);
        let long_extent = if tall { size.y } else { size.x };
        let mut min_cov = f32::MAX;
        let mut max_cov = f32::MIN;
        let mut worst_at = 0.0;
        for step in 0..=800 {
            let along = long_extent * (step as f32 + 0.5) / 801.0;
            let point = if tall {
                Vec2::new(size.x * 0.5, along)
            } else {
                Vec2::new(along, size.y * 0.5)
            };
            let (single, _) = probe.aa_band_coverage(point, dx, dy);
            let aniso = probe.aniso_shader_fix(point, dx, dy, MAX_ANISO_SAMPLES_TEXT);
            let cov = aniso.min(single);
            if cov < min_cov {
                min_cov = cov;
                worst_at = along;
            }
            max_cov = max_cov.max(cov);
        }
        println!(
            "{label}: stroke-center coverage min {min_cov:.3} (at {worst_at:.0}du) max {max_cov:.3}"
        );
    }
}

// ---- hairline dilation + fade probes (the distance_terms_coverage mirror) --------

/// Sub-floor stroke fixture: a 40 design-unit-wide tall stroke viewed at
/// 50 du/px with a 1.5px hairline floor, so the floor is 75 du and each curve
/// dilates by (75 − 40) / 2.
const STROKE_NATURAL_DU: f32 = 40.0;
const STROKE_DU_PER_PX: f32 = 50.0;
const HAIRLINE_MIN_PX: f32 = 1.5;
const STROKE_TARGET_DU: f32 = STROKE_DU_PER_PX * HAIRLINE_MIN_PX;
const STROKE_HEIGHT_DU: f32 = 4000.0;

fn subfloor_stroke_probe() -> Probe {
    rectangle_probe(
        Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU),
        1,
        STROKE_NATURAL_DU,
    )
}

/// The dilation contract, sign convention included: a sub-floor stroke
/// dilated to the hairline floor must render exactly like a stroke whose
/// natural width IS the floor, across the whole cross-axis profile, on the
/// `distance_terms_coverage` (AA Off) path. The failure mode this guards: the
/// inside-positive ramp applying the dilation with the inside-negative sign,
/// eroding sub-floor strokes to hollow rims.
#[test]
fn dilated_subfloor_stroke_matches_at_floor_stroke_profile() {
    let dilated = subfloor_stroke_probe();
    let at_floor = rectangle_probe(
        Vec2::new(STROKE_TARGET_DU, STROKE_HEIGHT_DU),
        1,
        STROKE_TARGET_DU,
    );
    let pixel = Vec2::splat(STROKE_DU_PER_PX);
    let dilation_max = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;
    let y = STROKE_HEIGHT_DU * 0.5;
    // The dilated silhouettes coincide when the centers align: thin center
    // 20 du ↔ floor center 37.5 du.
    let center_offset = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;

    for step in -40..=80 {
        let x = STROKE_NATURAL_DU * 0.5 + (step as f32) * 2.0;
        let dilated_cov =
            dilated.distance_coverage(Vec2::new(x, y), pixel, dilation_max, STROKE_TARGET_DU);
        let floor_cov = at_floor.distance_coverage(
            Vec2::new(x + center_offset, y),
            pixel,
            0.0,
            STROKE_TARGET_DU,
        );
        assert!(
            (dilated_cov - floor_cov).abs() < 1.0e-3,
            "x {x:.1}: dilated sub-floor stroke covers {dilated_cov:.4} but the \
             naturally-at-floor stroke covers {floor_cov:.4}",
        );
    }
}

/// `Fade { exponent }` scales every `distance_terms_coverage` evaluation by
/// `(natural / floor)^exponent` from that evaluation's winning curve (its
/// dilation and its contour's packed exponent) — nothing else about the
/// profile changes.
#[test]
fn fade_scales_subfloor_stroke_coverage_by_natural_ratio() {
    let full_probe = subfloor_stroke_probe();
    let pixel = Vec2::splat(STROKE_DU_PER_PX);
    let dilation_max = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;
    let y = STROKE_HEIGHT_DU * 0.5;

    for exponent in [1.0_f32, 2.0] {
        let faded_probe = rectangle_probe_with_fade(
            Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU),
            1,
            STROKE_NATURAL_DU,
            exponent,
        );
        let factor = (STROKE_NATURAL_DU / STROKE_TARGET_DU).powf(exponent);
        for step in -40..=80 {
            let point = Vec2::new(STROKE_NATURAL_DU * 0.5 + (step as f32) * 2.0, y);
            let full = full_probe.distance_coverage(point, pixel, dilation_max, STROKE_TARGET_DU);
            let faded = faded_probe.distance_coverage(point, pixel, dilation_max, STROKE_TARGET_DU);
            assert!(
                (faded - full * factor).abs() < 1.0e-4,
                "exponent {exponent}, x {:.1}: faded coverage {faded:.4} should be full \
                 {full:.4} × {factor:.4}",
                point.x,
            );
        }
    }
}

/// Text paths never use dilation, so
/// a text path's fade factor stays 1 under any exponent.
#[test]
fn text_paths_ignore_fade_exponent_without_dilation() {
    let plain_probe = rectangle_probe(Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU), 1, 0.0);
    let faded_probe =
        rectangle_probe_with_fade(Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU), 1, 0.0, 4.0);
    let pixel = Vec2::splat(STROKE_DU_PER_PX);
    let y = STROKE_HEIGHT_DU * 0.5;

    for step in -40..=80 {
        let point = Vec2::new(STROKE_NATURAL_DU * 0.5 + (step as f32) * 2.0, y);
        let plain = plain_probe.distance_coverage(point, pixel, 0.0, 0.0);
        let faded = faded_probe.distance_coverage(point, pixel, 0.0, 0.0);
        assert!(
            (plain - faded).abs() < 1.0e-6,
            "x {:.1}: fade exponent changed an undilated path's coverage \
             ({plain:.4} vs {faded:.4})",
            point.x,
        );
    }
}

/// The `aa_band` feeder tracks the same winning dilation: the union signed
/// distance (`sd.y`) of a dilated sub-floor stroke matches the
/// naturally-at-floor stroke, and the sample's dilation feeds the same fade
/// factor as the Off path.
#[test]
fn signed_distance_sample_tracks_winning_dilation() {
    let dilated = rectangle_probe_with_fade(
        Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU),
        1,
        STROKE_NATURAL_DU,
        1.0,
    );
    let at_floor = rectangle_probe_with_fade(
        Vec2::new(STROKE_TARGET_DU, STROKE_HEIGHT_DU),
        1,
        STROKE_TARGET_DU,
        1.0,
    );
    let edge_width = STROKE_DU_PER_PX * EDGE_FILTER_WIDTH;
    let dilation_max = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;
    let scan_width = edge_width + dilation_max;
    let scan_width_sq = scan_width * scan_width;
    let y = STROKE_HEIGHT_DU * 0.5;
    let center_offset = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;

    let center = Vec2::new(STROKE_NATURAL_DU * 0.5, y);
    let sample = dilated.signed_distance_sample(center, scan_width_sq, STROKE_TARGET_DU);
    assert!(
        (sample.dilation - dilation_max).abs() < 1.0e-4,
        "the stroke's own curves should win with dilation {dilation_max}, got {}",
        sample.dilation,
    );
    assert_eq!(sample.fade_exponent, 1.0);
    let floor_sample = at_floor.signed_distance_sample(
        center + Vec2::new(center_offset, 0.0),
        scan_width_sq,
        STROKE_TARGET_DU,
    );
    assert!(
        (sample.sd.y - floor_sample.sd.y).abs() < 1.0e-3,
        "dilated faded-lane signed distance {:.4} should match the at-floor stroke {:.4}",
        sample.sd.y,
        floor_sample.sd.y,
    );
    assert!(
        floor_sample.dilation.abs() < 1.0e-6,
        "an at-floor stroke needs no dilation, got {}",
        floor_sample.dilation,
    );
}

/// The abut-line fix: a fading minor tick and a never-fading spine merged
/// into ONE path, combined as mix(exempt, union, fade factor). The exempt
/// spine interior renders exactly as it would alone (a fading neighbor
/// cannot dim it — the dotted-spine defect of single-winning-curve fade
/// selection), the tick interior matches an isolated faded tick, no point on
/// the shared row renders darker than the same geometry with every contour
/// fading, and in the undilated regime (strokes above the hairline floor,
/// fade factor 1) the junction is union-interior at full alpha — the
/// max-combine defect put a half-alpha line there, the two lanes' AA ramps
/// each reaching ~0.5 where the contours abut.
#[test]
fn merged_mixed_fade_path_has_no_junction_dip() {
    // Spine: 40 du wide, x ∈ [0, 40], fade-exempt (exponent 0).
    // Tick: 800 du long, x ∈ [40, 840], 40 du tall, fading (exponent 1).
    let spine_size = Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU);
    let tick_min = Vec2::new(STROKE_NATURAL_DU, STROKE_HEIGHT_DU * 0.5);
    let tick_size = Vec2::new(800.0, STROKE_NATURAL_DU);
    let merged_probe = |spine_fade: f32| {
        let glyph = Glyph {
            character: '-',
            id:        0,
            bounds:    Bounds {
                min: Vec2::ZERO,
                max: Vec2::new(tick_min.x + tick_size.x, spine_size.y),
            },
            contours:  vec![
                rectangle_contour(Vec2::ZERO, spine_size, STROKE_NATURAL_DU, spine_fade),
                rectangle_contour(tick_min, tick_size, STROKE_NATURAL_DU, 1.0),
            ],
        };
        let packed = super::build_packed_glyph(glyph, 1);
        let band_count = (packed.bands().len() / 2) as u32;
        Probe {
            record:           PackedPathRecord::new(
                packed.bounds(),
                0,
                band_count,
                band_count,
                band_count,
                STROKE_NATURAL_DU,
            ),
            curves:           packed.curves().to_vec(),
            bands:            packed.bands().to_vec(),
            neighbor_witness: NeighborWitness::NearestCurve,
            distance_walk:    DistanceWalk::FullWindow,
        }
    };
    let mixed = merged_probe(0.0);
    let uniform = merged_probe(1.0);
    let spine_only = rectangle_probe(spine_size, 1, STROKE_NATURAL_DU);
    let tick_only = rectangle_probe_with_fade(tick_size, 1, STROKE_NATURAL_DU, 1.0);

    let pixel = Vec2::splat(STROKE_DU_PER_PX);
    let dilation_max = (STROKE_TARGET_DU - STROKE_NATURAL_DU) * 0.5;
    let row_y = tick_min.y + tick_size.y * 0.5;
    let coverage = |probe: &Probe, point: Vec2| {
        probe.distance_coverage(point, pixel, dilation_max, STROKE_TARGET_DU)
    };

    // The exempt spine renders exactly as it would alone.
    let spine_center = Vec2::new(spine_size.x * 0.5, row_y);
    let spine_in_merged = coverage(&mixed, spine_center);
    let spine_alone = coverage(&spine_only, spine_center);
    assert!(
        (spine_in_merged - spine_alone).abs() < 1.0e-4,
        "exempt spine in the merged path covers {spine_in_merged:.4}, alone {spine_alone:.4}"
    );

    // The fading tick interior matches an isolated faded tick.
    let tick_center_merged = Vec2::new(tick_min.x + tick_size.x * 0.5, row_y);
    let tick_center_alone = tick_size * 0.5;
    let tick_in_merged = coverage(&mixed, tick_center_merged);
    let tick_alone = coverage(&tick_only, tick_center_alone);
    assert!(
        (tick_in_merged - tick_alone).abs() < 1.0e-4,
        "fading tick in the merged path covers {tick_in_merged:.4}, alone {tick_alone:.4}"
    );

    // Pointwise along the shared row: exempting the spine never renders
    // darker than the all-fading merged path, and never darker than the
    // spine alone — no junction dip.
    for step in 0..=400 {
        let x = (step as f32).mul_add(0.5, spine_size.x - 60.0);
        let point = Vec2::new(x, row_y);
        let cov = coverage(&mixed, point);
        let uniform_cov = coverage(&uniform, point);
        let spine_cov = coverage(&spine_only, point);
        assert!(
            cov >= uniform_cov - 1.0e-4,
            "x={x:.1}: mixed-fade coverage {cov:.4} below all-fading {uniform_cov:.4}"
        );
        assert!(
            cov >= spine_cov - 1.0e-4,
            "x={x:.1}: mixed-fade coverage {cov:.4} below the spine alone {spine_cov:.4}"
        );
    }

    // Undilated regime (the zoomed-in view): strokes are many pixels wide,
    // every per-curve dilation is 0 and the fade factor is 1, so the mixed
    // path must render identically to the all-fading one — in particular the
    // junction at x = 40 is union-interior at full alpha. hairline_target 0
    // disables dilation and the fade, exactly as the shader does for runs
    // whose strokes sit above the floor.
    let fine_pixel = Vec2::splat(2.0);
    let fine = |probe: &Probe, point: Vec2| probe.distance_coverage(point, fine_pixel, 0.0, 0.0);
    for step in 0..=200 {
        let x = (step as f32).mul_add(0.1, spine_size.x - 10.0);
        let point = Vec2::new(x, row_y);
        let cov = fine(&mixed, point);
        let uniform_cov = fine(&uniform, point);
        assert!(
            (cov - uniform_cov).abs() < 1.0e-4,
            "x={x:.2}: undilated mixed coverage {cov:.4} differs from all-fading {uniform_cov:.4}"
        );
    }
    let junction = fine(&mixed, Vec2::new(spine_size.x, row_y));
    assert!(
        junction >= 1.0 - 1.0e-4,
        "the spine/tick junction must be union-interior at full alpha, got {junction:.4}"
    );
}
