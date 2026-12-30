//! Generic atlas for non-text analytic paths.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::Range;

use bevy::prelude::Assets;
use bevy::render::storage::ShaderBuffer;
use hana_kana::ToU32;
use hana_kana::ToUsize;

use super::BandRecord;
use super::CurveRecord;
use super::PackedPathRecord;
use super::PathAtlasHandles;
use super::PathOutline;
use super::packing;
use super::packing::BandLayout;
use super::packing::PackedPath;
use crate::render::Dirty;
use crate::render::material_table;
use crate::render::material_table::RetainedBatchBufferUploads;

/// Compact atlas keyed by caller-owned stable path identities.
#[derive(Debug)]
pub(crate) struct PathAtlas<K> {
    slots:                              HashMap<K, PathSlot>,
    #[cfg(test)]
    pub(in crate::render) paths_packed: usize,
    curves:                             Vec<CurveRecord>,
    bands:                              Vec<BandRecord>,
    path_records:                       Vec<PackedPathRecord>,
    revision:                           u32,
    publication:                        AtlasState,
}

impl<K> Default for PathAtlas<K> {
    fn default() -> Self {
        Self {
            slots:                     HashMap::new(),
            #[cfg(test)]
            paths_packed:              0,
            curves:                    Vec::new(),
            bands:                     Vec::new(),
            path_records:              Vec::new(),
            revision:                  0,
            publication:               AtlasState::Unpublished,
        }
    }
}

impl<K> PathAtlas<K>
where
    K: Clone + Eq + Hash,
{
    /// Rebuilds the atlas from the caller's live path set. Band counts scale
    /// per axis so each band spans about `target_band_extent` design units.
    pub(crate) fn rebuild<I>(&mut self, paths: I, target_band_extent: f32)
    where
        I: IntoIterator<Item = (K, PathOutline)>,
    {
        self.slots.clear();
        self.curves.clear();
        self.bands.clear();
        self.path_records.clear();

        for (key, path) in paths {
            let curves = self.curves.len();
            let bands = self.bands.len();
            #[cfg(test)]
            {
                self.paths_packed += 1;
            }
            let (packed, record) = pack(path, target_band_extent, bands.to_u32());
            let index = self.path_records.len().to_u32();
            self.curves.extend_from_slice(packed.curves());
            self.bands.extend(rebased_bands(&packed, curves.to_u32()));
            self.path_records.push(record);
            self.slots.insert(
                key,
                PathSlot {
                    index,
                    curves: curves..self.curves.len(),
                    bands: bands..self.bands.len(),
                },
            );
        }

        self.revision = self.revision.wrapping_add(1);
        if self.path_records.is_empty() {
            self.publication = AtlasState::Unpublished;
        }
    }

    /// Stage whole buffers only after all paths fit. The caller must rebuild on failure.
    pub(in crate::render) fn try_patch(
        &mut self,
        paths: impl IntoIterator<Item = (K, PathOutline)>,
        target_band_extent: f32,
        uploads: &mut RetainedBatchBufferUploads,
    ) -> AtlasPatchResult {
        if !self.upload_is_current() {
            return AtlasPatchResult::RebuildRequired;
        }
        let mut changed = ChangedAtlasTables::default();
        for (key, path) in paths {
            let Some(slot) = self.slots.get(&key) else {
                return AtlasPatchResult::RebuildRequired;
            };
            let index = slot.index.to_usize();
            let curves = slot.curves.clone();
            let bands = slot.bands.clone();
            #[cfg(test)]
            {
                self.paths_packed += 1;
            }
            let (packed, record) = pack(path, target_band_extent, bands.start.to_u32());
            if packed.curves().len() != curves.len() || packed.bands().len() != bands.len() {
                return AtlasPatchResult::RebuildRequired;
            }
            for (dest, band) in self.bands[bands]
                .iter_mut()
                .zip(rebased_bands(&packed, curves.start.to_u32()))
            {
                replace_changed(std::slice::from_mut(dest), &[band], &mut changed.bands);
            }
            replace_changed(
                &mut self.curves[curves],
                packed.curves(),
                &mut changed.curves,
            );
            replace_changed(
                &mut self.path_records[index..=index],
                &[record],
                &mut changed.records,
            );
        }
        let AtlasState::Published { handles, .. } = &self.publication else {
            return AtlasPatchResult::RebuildRequired;
        };
        for (dirty, handle, bytes) in [
            (
                changed.curves,
                &handles.curves,
                bytemuck::cast_slice::<_, u8>(&self.curves),
            ),
            (
                changed.bands,
                &handles.bands,
                bytemuck::cast_slice::<_, u8>(&self.bands),
            ),
            (
                changed.records,
                &handles.path_records,
                bytemuck::cast_slice::<_, u8>(&self.path_records),
            ),
        ] {
            if dirty.is_set() {
                material_table::stage_retained_batch_buffer_upload(uploads, handle, bytes.to_vec());
            }
        }
        AtlasPatchResult::Patched
    }

    /// Atlas slot for `key`, if the last rebuild included it.
    #[must_use]
    pub(crate) fn index(&self, key: &K) -> Option<u32> {
        self.slots.get(key).map(|slot| slot.index)
    }

    /// Whether the current path indices have matching GPU buffers.
    #[must_use]
    pub(crate) const fn upload_is_current(&self) -> bool {
        matches!(&self.publication, AtlasState::Published { revision, .. } if *revision == self.revision)
    }

    /// Uploads atlas storage buffers when the compact atlas changed.
    pub(crate) fn upload(
        &mut self,
        storage_buffers: &mut Assets<ShaderBuffer>,
    ) -> AtlasPublication {
        if self.path_records.is_empty() {
            return AtlasPublication::Empty;
        }
        if let AtlasState::Published { handles, revision } = &self.publication
            && *revision == self.revision
        {
            return AtlasPublication::Unchanged(handles.clone());
        }

        let handles = PathAtlasHandles {
            curves:       storage_buffers.add(ShaderBuffer::from(self.curves.clone())),
            bands:        storage_buffers.add(ShaderBuffer::from(self.bands.clone())),
            path_records: storage_buffers.add(ShaderBuffer::from(self.path_records.clone())),
        };
        self.publication = AtlasState::Published {
            revision: self.revision,
            handles:  handles.clone(),
        };
        AtlasPublication::Replaced(handles)
    }
}

pub(in crate::render) enum AtlasPatchResult {
    Patched,
    RebuildRequired,
}

#[derive(Debug)]
struct PathSlot {
    index:  u32,
    curves: Range<usize>,
    bands:  Range<usize>,
}

#[derive(Default)]
struct ChangedAtlasTables {
    curves:  Dirty,
    bands:   Dirty,
    records: Dirty,
}

fn replace_changed<T: bytemuck::Pod>(dest: &mut [T], source: &[T], dirty: &mut Dirty) {
    if bytemuck::cast_slice::<_, u8>(dest) != bytemuck::cast_slice::<_, u8>(source) {
        dest.copy_from_slice(source);
        dirty.mark();
    }
}

fn rebased_bands(path: &PackedPath, start: u32) -> impl Iterator<Item = BandRecord> {
    path.bands().iter().map(move |band| BandRecord {
        start: band.start + start,
        ..*band
    })
}

fn pack(
    path: PathOutline,
    target_band_extent: f32,
    band_start: u32,
) -> (PackedPath, PackedPathRecord) {
    // At about 1e6 design units, float32 cancellation changes the direction of the
    // shader's field normal. Lines then appear wavy at grazing angles. Coverage
    // does not depend on scale, so unit coordinates restore precision without changing it.
    let (path, scale) = path.normalized();
    let minimum_feature_size = path.minimum_feature_size();
    // For convex marks with straight edges, multiply the edge band ramps of each
    // half-plane polygon. This avoids radial field bulges at grazing corners.
    // Curved marks such as elliptical cap arcs use one band. Each fragment checks
    // each curve once. Multiple bands can miss the nearest curve at grazing angles.
    let packed = if minimum_feature_size > 0.0 && packing::path_is_straight_polygon(&path) {
        packing::build_packed_polygons(path)
    } else {
        let layout = if minimum_feature_size > 0.0 {
            BandLayout::uniform(1)
        } else {
            BandLayout::for_extents(path.bounds, target_band_extent / scale, path.curve_count())
        };
        packing::build_packed_path_with_layout(path, layout)
    };
    let record = PackedPathRecord::new(
        packed.bounds(),
        band_start,
        packed.horizontal_band_count(),
        band_start + packed.horizontal_band_count(),
        packed.vertical_band_count(),
        minimum_feature_size,
    );
    (packed, record)
}

/// Result of publishing all three atlas tables as one drawing revision.
#[derive(Clone, Debug)]
pub(crate) enum AtlasPublication {
    /// No visible paths have been packed.
    Empty,
    /// The previously published buffers already cover this revision.
    Unchanged(PathAtlasHandles),
    /// A complete new set of buffers replaces the previous drawing revision.
    Replaced(PathAtlasHandles),
}

/// Authoritative readiness of the handles bound by live path materials.
#[derive(Debug, Default)]
pub(crate) enum AtlasState {
    #[default]
    Unpublished,
    Published {
        handles:  PathAtlasHandles,
        revision: u32,
    },
}

#[cfg(test)]
mod tests {
    use bevy::math::Vec2;

    use super::*;
    use crate::render::analytic_paths::Bounds;

    #[test]
    fn path_atlas_publication_tracks_empty_current_and_rebuilt_tables() -> Result<(), String> {
        let mut atlas = PathAtlas::<u32>::default();
        let mut buffers = Assets::<ShaderBuffer>::default();
        assert!(!atlas.upload_is_current());
        assert!(matches!(
            atlas.upload(&mut buffers),
            AtlasPublication::Empty
        ));
        let path = PathOutline {
            bounds:   Bounds {
                min: Vec2::ZERO,
                max: Vec2::new(20.0, 12.0),
            },
            contours: vec![super::super::PathContour {
                segments:             vec![super::super::QuadraticSegment {
                    start:   Vec2::ZERO,
                    control: Vec2::new(10.0, 4.0),
                    end:     Vec2::new(20.0, 12.0),
                }],
                minimum_feature_size: 0.0,
                fade_exponent:        0.0,
                role:                 super::super::ContourRole::Ink,
            }],
        };
        atlas.rebuild([(7, path.clone())], 8.0);
        assert!(!atlas.upload_is_current());
        let AtlasPublication::Replaced(first) = atlas.upload(&mut buffers) else {
            return Err("first publication replaces all tables".to_owned());
        };
        assert!(atlas.upload_is_current());
        assert_eq!(atlas.index(&7), Some(0));
        assert_eq!(buffers.len(), 3);
        assert_eq!(
            buffers
                .get(&first.curves)
                .and_then(ShaderBuffer::cast_slice::<CurveRecord>),
            Some(atlas.curves.as_slice())
        );
        assert_eq!(
            buffers
                .get(&first.bands)
                .and_then(ShaderBuffer::cast_slice::<BandRecord>),
            Some(atlas.bands.as_slice())
        );
        assert_eq!(
            buffers
                .get(&first.path_records)
                .and_then(ShaderBuffer::cast_slice::<PackedPathRecord>),
            Some(atlas.path_records.as_slice())
        );
        assert!(
            matches!(atlas.upload(&mut buffers), AtlasPublication::Unchanged(handles) if handles.curves == first.curves && handles.bands == first.bands && handles.path_records == first.path_records)
        );
        assert_eq!(buffers.len(), 3);
        atlas.rebuild([(8, path)], 8.0);
        assert!(!atlas.upload_is_current());
        assert!(
            matches!(atlas.upload(&mut buffers), AtlasPublication::Replaced(handles) if handles.curves != first.curves)
        );
        assert!(atlas.upload_is_current());
        atlas.rebuild([], 8.0);
        assert!(!atlas.upload_is_current());
        assert!(matches!(
            atlas.upload(&mut buffers),
            AtlasPublication::Empty
        ));
        Ok(())
    }
}
