//! The scroll thumb's paint and geometry.

use super::thumb_style::INDICATOR_FULL_WIDTH;
use super::thumb_style::INDICATOR_QUIET_CONTRAST;
use super::thumb_style::INDICATOR_QUIET_WIDTH;
use crate::BoundingBox;
use crate::panel::constants::INDICATOR_MAX_FLOOR_TRACK_SHARE;
use crate::panel::constants::INDICATOR_MIN_LENGTH;
use crate::panel::constants::INDICATOR_MIN_OVERSCROLL_LENGTH;
use crate::panel::scroll::ScrollIndicatorState;

/// How an overflowing view's thumb looks. One state sets both the width and
/// the contrast, so the two always move together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ThumbLook {
    /// At rest: thin and low in contrast.
    Quiet,
    /// The fade from full back to quiet. `full_share` falls from one to zero.
    Fading(FadeShare),
    /// While the view scrolls, and through the hold after it.
    Full,
}

/// The full look's share during a fade, strictly between zero and one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FadeShare(f32);

impl From<f32> for ThumbLook {
    fn from(full_share: f32) -> Self {
        if full_share >= 1.0 {
            Self::Full
        } else if full_share > 0.0 {
            Self::Fading(FadeShare(full_share))
        } else {
            Self::Quiet
        }
    }
}

impl ThumbLook {
    /// Zero for the quiet look, one for the full look.
    pub(super) const fn full_share(self) -> f32 {
        match self {
            Self::Quiet => 0.0,
            Self::Fading(FadeShare(full_share)) => full_share,
            Self::Full => 1.0,
        }
    }

    fn width(self) -> f32 {
        (INDICATOR_FULL_WIDTH - INDICATOR_QUIET_WIDTH)
            .mul_add(self.full_share(), INDICATOR_QUIET_WIDTH)
    }

    /// The share of the full thumb's ink alpha that this look paints.
    fn contrast(self) -> f32 {
        (1.0 - INDICATOR_QUIET_CONTRAST).mul_add(self.full_share(), INDICATOR_QUIET_CONTRAST)
    }
}

/// The track uses the view's child clip box, inside its border, including padding.
/// Overflow and the length ratio use the separate padding-excluded viewport.
/// All dimensions here are solved layout points, independent of panel units.
/// Content that overflows always shows a thumb; `look` sets its width and contrast.
pub(crate) fn solve_indicator(
    clip_box: BoundingBox,
    viewport_height: f32,
    content_height: f32,
    offset: f32,
    overscroll: f32,
    look: ThumbLook,
) -> ScrollIndicatorState {
    let max = (content_height - viewport_height).max(0.0);
    let inset = ScrollIndicatorState::INSET_POINTS;
    let track = 2.0_f32.mul_add(-inset, clip_box.height).max(0.0);
    let full_width_with_insets = 2.0_f32.mul_add(inset, INDICATOR_FULL_WIDTH);
    // The fit check uses the full width, so a thumb never shows quiet and then
    // hides when it grows to full.
    if max <= 0.0 || track <= 0.0 || clip_box.width < full_width_with_insets {
        return ScrollIndicatorState::Hidden;
    }
    // Reserve one track inset for travel. On very short tracks, keep half for the thumb.
    let length_limit = (track - inset).max(track * INDICATOR_MAX_FLOOR_TRACK_SHARE);
    let minimum_length = INDICATOR_MIN_LENGTH.min(length_limit);
    let natural_length = (track * viewport_height / content_height)
        .max(minimum_length)
        .min(track);
    let length = if overscroll == 0.0 {
        natural_length
    } else {
        (natural_length - overscroll.abs())
            .max(INDICATOR_MIN_OVERSCROLL_LENGTH)
            .min(natural_length)
    };
    // Keep the full thumb's minimum aspect ratio on short tracks and during overscroll.
    let width = look
        .width()
        .min(length * (INDICATOR_FULL_WIDTH / INDICATOR_MIN_LENGTH));
    let track_top = clip_box.y + inset;
    let top = if overscroll < 0.0 {
        track_top
    } else if overscroll > 0.0 {
        track_top + track - length
    } else {
        (offset / max)
            .clamp(0.0, 1.0)
            .mul_add(track - length, track_top)
    };
    // The right edge stays put, so a wider thumb grows toward the content.
    ScrollIndicatorState::Shown {
        thumb:   BoundingBox {
            x: clip_box.x + clip_box.width - inset - width,
            y: top,
            width,
            height: length,
        },
        opacity: look.contrast(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_row_list_keeps_the_wide_thumb_long_at_the_track_end() -> Result<(), String> {
        let viewport = BoundingBox {
            x:      0.0,
            y:      0.0,
            width:  100.0,
            height: 22.5,
        };
        let content_height = 7.0 * viewport.height;
        let max_offset = content_height - viewport.height;
        for look in [ThumbLook::Full, ThumbLook::from(0.5), ThumbLook::Quiet] {
            let ScrollIndicatorState::Shown { thumb, .. } = solve_indicator(
                viewport,
                viewport.height,
                content_height,
                max_offset,
                0.0,
                look,
            ) else {
                return Err("the one-row list must show a thumb".to_owned());
            };
            assert_eq!(thumb.width, look.width());
            assert!(thumb.y > ScrollIndicatorState::INSET_POINTS);
            assert_eq!(
                thumb.y + thumb.height,
                viewport.height - ScrollIndicatorState::INSET_POINTS
            );
            assert!(thumb.height >= 2.5 * thumb.width, "{look:?} {thumb:?}");
        }
        Ok(())
    }

    #[test]
    fn short_list_thumb_keeps_its_minimum_length_and_reaches_the_track_end() -> Result<(), String> {
        let viewport = BoundingBox {
            x:      0.0,
            y:      10.0,
            width:  100.0,
            height: 29.0,
        };
        let content_height = 7.0 * viewport.height;
        let max_offset = content_height - viewport.height;
        for look in [ThumbLook::Full, ThumbLook::Quiet] {
            let thumb_at = |offset| {
                let ScrollIndicatorState::Shown { thumb, .. } =
                    solve_indicator(viewport, viewport.height, content_height, offset, 0.0, look)
                else {
                    return Err("the short list must show a thumb".to_owned());
                };
                Ok(thumb)
            };
            let start = thumb_at(0.0)?;
            let end = thumb_at(max_offset)?;
            assert_eq!(start.y, viewport.y + ScrollIndicatorState::INSET_POINTS);
            assert!(end.y > start.y);
            assert_eq!(
                end.y + end.height,
                viewport.y + viewport.height - ScrollIndicatorState::INSET_POINTS
            );
            assert_eq!(start.height, INDICATOR_MIN_LENGTH);
            assert_eq!(end.height, start.height);
        }
        Ok(())
    }

    #[test]
    fn scroll_indicator_thumb_tracks_fraction_and_shortens_at_pulled_edges() -> Result<(), String> {
        let viewport = BoundingBox {
            x:      10.0,
            y:      20.0,
            width:  100.0,
            height: 100.0,
        };
        let thumb_at = |offset, overscroll| {
            let ScrollIndicatorState::Shown { thumb, .. } = solve_indicator(
                viewport,
                viewport.height,
                400.0,
                offset,
                overscroll,
                ThumbLook::Full,
            ) else {
                return Err("overflow must show a thumb".to_string());
            };
            Ok(thumb)
        };
        let start = thumb_at(0.0, 0.0)?;
        assert_eq!(
            start,
            BoundingBox {
                x:      101.5,
                y:      21.5,
                width:  7.0,
                height: 24.25,
            }
        );
        let middle = thumb_at(150.0, 0.0)?;
        assert_eq!(middle.y, 57.875);
        let pulled = thumb_at(0.0, -50.0)?;
        assert_eq!(pulled.height, INDICATOR_MIN_OVERSCROLL_LENGTH);
        assert_eq!(pulled.y, 21.5);
        assert!(pulled.height >= 2.5 * pulled.width);
        let end = thumb_at(300.0, 50.0)?;
        assert_eq!(end.y + end.height, 118.5);
        for look in [ThumbLook::Quiet, ThumbLook::Full] {
            assert_eq!(
                solve_indicator(viewport, viewport.height, 100.0, 0.0, 0.0, look),
                ScrollIndicatorState::Hidden
            );
        }
        // At rest the thumb keeps its place and right edge, thinner and dimmer.
        assert_eq!(
            solve_indicator(viewport, viewport.height, 400.0, 0.0, 0.0, ThumbLook::Quiet),
            ScrollIndicatorState::Shown {
                thumb:   BoundingBox {
                    x:      104.5,
                    y:      21.5,
                    width:  4.0,
                    height: 24.25,
                },
                opacity: 0.35,
            }
        );
        let ScrollIndicatorState::Shown { thumb, .. } = solve_indicator(
            viewport,
            viewport.height,
            2_000.0,
            0.0,
            0.0,
            ThumbLook::Full,
        ) else {
            return Err("overflow must show the minimum-length thumb".to_owned());
        };
        assert_eq!(thumb.height, INDICATOR_MIN_LENGTH);
        let narrow = BoundingBox {
            width: 12.0,
            ..viewport
        };
        for look in [ThumbLook::Quiet, ThumbLook::Full] {
            let ScrollIndicatorState::Shown { thumb, .. } =
                solve_indicator(narrow, narrow.height, 400.0, 0.0, 0.0, look)
            else {
                return Err("a 12 pt view must show a thumb".to_owned());
            };
            assert!(thumb.x > narrow.x && thumb.x + thumb.width < narrow.x + narrow.width);
        }
        Ok(())
    }
}
