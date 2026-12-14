use std::borrow::Cow;
use std::collections::HashMap;

use bevy::math::Vec2;
use hana_kana::ToF32;
use unicode_segmentation::UnicodeSegmentation;

use super::layout_engine::ComputedLayout;
use super::layout_engine::MeasureTextFn;
use super::sizing;
use crate::layout::FontFeatures;
use crate::layout::FontSlant;
use crate::layout::TextDimensions;
use crate::layout::TextMeasure;
use crate::layout::TextSizing;
use crate::layout::TextStyle;
use crate::layout::TextWrap;
use crate::layout::element::ElementContent;
use crate::layout::element::LayoutTree;

/// Allow for the rounding lost when a Fit box adds and removes its chrome.
const TEXT_FIT_TOLERANCE: f32 = 1e-4;

/// Allow two em of shrink from shaping at the end of the prefix.
const SHAPING_ALLOWANCE_EM: f32 = 2.0;

const fn is_breaking_whitespace(character: char) -> bool {
    character.is_whitespace() && !matches!(character, '\u{a0}' | '\u{202f}')
}

fn has_nonbreaking_space(text: &str) -> bool {
    text.contains('\u{a0}') || text.contains('\u{202f}')
}

fn displayed_word(word: &str) -> Cow<'_, str> {
    if has_nonbreaking_space(word) {
        Cow::Owned(
            word.chars()
                .map(|character| match character {
                    '\u{a0}' | '\u{202f}' => ' ',
                    other => other,
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(word)
    }
}

const fn fit_width_limit(max_width: f32) -> f32 {
    max_width.max(0.0).mul_add(TEXT_FIT_TOLERANCE, max_width)
}

fn fits_width(width: f32, max_width: f32) -> bool { width <= fit_width_limit(max_width) }

/// A single line of wrapped text with its measured width.
#[derive(Clone, Debug, Default)]
pub(super) struct WrappedLine {
    pub(super) text:  String,
    pub(super) width: f32,
}

/// Pre-computed word-wrap results for a text element.
#[derive(Clone, Debug)]
pub(super) struct WrappedText {
    pub(super) lines:       Vec<WrappedLine>,
    pub(super) line_height: f32,
}

/// Reuses exact measurements of words and graphemes within one layout solve.
#[derive(Default)]
pub(super) struct WrapWidthCache<'a> {
    styles: HashMap<MeasureKey, StyleWidths<'a>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MeasureKey {
    font_id:        u16,
    size:           u32,
    weight:         u32,
    slant:          u8,
    line_height:    u32,
    letter_spacing: u32,
    word_spacing:   u32,
    font_features:  FontFeatures,
}

impl MeasureKey {
    const fn new(style: &TextMeasure) -> Self {
        let TextMeasure {
            font_id,
            size,
            weight,
            slant,
            line_height,
            letter_spacing,
            word_spacing,
            font_features,
        } = *style;
        Self {
            font_id,
            size: size.to_bits(),
            weight: weight.0.to_bits(),
            slant: match slant {
                FontSlant::Normal => 0,
                FontSlant::Italic => 1,
                FontSlant::Oblique => 2,
            },
            line_height: line_height.to_bits(),
            letter_spacing: letter_spacing.to_bits(),
            word_spacing: word_spacing.to_bits(),
            font_features,
        }
    }
}

#[derive(Default)]
struct StyleWidths<'a> {
    widths:         HashMap<&'a str, f32>,
    refined_minima: HashMap<&'a str, f32>,
}

impl<'a> WrapWidthCache<'a> {
    /// Estimate the largest word minimum from the whole word and its separate graphemes.
    pub(super) fn min_content_width(
        &mut self,
        text: &'a str,
        natural_width: f32,
        style: &TextMeasure,
        measure: &MeasureTextFn,
    ) -> f32 {
        self.content_width(text, natural_width, style, measure, false)
    }

    pub(super) fn refined_min_content_width(
        &mut self,
        text: &'a str,
        natural_width: f32,
        style: &TextMeasure,
        measure: &MeasureTextFn,
    ) -> f32 {
        self.content_width(text, natural_width, style, measure, true)
    }

    fn content_width(
        &mut self,
        text: &'a str,
        natural_width: f32,
        style: &TextMeasure,
        measure: &MeasureTextFn,
        refine: bool,
    ) -> f32 {
        let StyleWidths {
            widths,
            refined_minima,
        } = self.styles.entry(MeasureKey::new(style)).or_default();
        if !has_nonbreaking_space(text) {
            widths.insert(text, natural_width);
        }
        let mut minimum: f32 = 0.0;
        for word in text
            .split(is_breaking_whitespace)
            .filter(|word| !word.is_empty())
        {
            if let Some(&cached) = refined_minima.get(word) {
                minimum = minimum.max(cached);
                continue;
            }
            let mut width_of = |part: &'a str| {
                *widths
                    .entry(part)
                    .or_insert_with(|| measure(&displayed_word(part), style).width)
            };
            let whole = width_of(word);
            if whole <= minimum {
                continue;
            }
            let mut estimate: f32 = 0.0;
            for grapheme in word.graphemes(true) {
                estimate = estimate.max(width_of(grapheme).min(whole));
                if estimate >= whole {
                    break;
                }
            }
            let word_minimum = if refine && estimate > minimum {
                let partition = narrowest_partition(word, estimate, style, |part| {
                    widths
                        .get(part)
                        .copied()
                        .unwrap_or_else(|| measure(&displayed_word(part), style).width)
                });
                let width = partition.map_or(estimate, |partition| {
                    partition.cuts[partition.cuts.len() - 1].width_limit
                });
                refined_minima.insert(word, width);
                width
            } else {
                estimate
            };
            minimum = minimum.max(word_minimum);
        }
        minimum
    }
}

#[derive(Clone, Copy)]
struct WordCut {
    start:       usize,
    line_width:  f32,
    width_limit: f32,
}

struct WordPartition {
    boundaries: Vec<PrefixEnd>,
    cuts:       Vec<WordCut>,
}

/// Find the narrowest partition within the prefix search limit.
/// Keep the best partition at each reachable boundary.
/// Stop when no reachable boundary can start another line.
fn narrowest_partition(
    word: &str,
    width_limit: f32,
    style: &TextMeasure,
    mut measure: impl FnMut(&str) -> f32,
) -> Option<WordPartition> {
    let boundaries: Vec<_> = std::iter::once(PrefixEnd::default())
        .chain(prefix_ends(word, |_| true))
        .collect();
    let last = boundaries.len() - 1;
    let allowance = PrefixAllowance::new(style, boundaries[last]);
    let mut cuts = vec![
        WordCut {
            start:       0,
            line_width:  0.0,
            width_limit: f32::INFINITY,
        };
        boundaries.len()
    ];
    cuts[0].width_limit = 0.0;
    let mut furthest = 0;
    for (start, start_boundary) in boundaries[..last].iter().enumerate() {
        if start > furthest {
            return None;
        }
        let prefix_width = cuts[start].width_limit;
        let limit = width_limit.min(cuts[last].width_limit);
        if prefix_width > limit {
            continue;
        }
        for (end, &boundary) in boundaries.iter().enumerate().skip(start + 1) {
            if prefix_width >= cuts[end].width_limit {
                continue;
            }
            let line_width = measure(&word[start_boundary.byte..boundary.byte]);
            if allowance.exceeds_limit(line_width, boundary, limit) {
                break;
            }
            let candidate = prefix_width.max(line_width);
            if candidate <= limit && candidate < cuts[end].width_limit {
                cuts[end] = WordCut {
                    start,
                    line_width,
                    width_limit: candidate,
                };
                furthest = furthest.max(end);
            }
        }
    }
    cuts[last]
        .width_limit
        .is_finite()
        .then_some(WordPartition { boundaries, cuts })
}

fn ends_at_punctuation(word: &str) -> bool {
    let mut graphemes = word.graphemes(true).rev();
    let Some(last) = graphemes.next() else {
        return false;
    };
    last.starts_with(['_', '.', '/', '-'])
        || last.starts_with(':')
            && graphemes
                .next()
                .is_some_and(|previous| previous.starts_with(':'))
}

#[derive(Clone, Copy)]
enum PrefixFit {
    Fits {
        index:      usize,
        dimensions: TextDimensions,
    },
    NoneFits {
        first_candidate: TextDimensions,
    },
}

enum PrefixPreference<'a> {
    Longest,
    Punctuation { word: &'a str, start: usize },
}

impl PrefixPreference<'_> {
    fn prefers(&self, end: usize) -> bool {
        match *self {
            Self::Longest => false,
            Self::Punctuation { word, start } => ends_at_punctuation(&word[start..end]),
        }
    }
}

/// A cut with cumulative counts from the start of the text.
#[derive(Clone, Copy, Default)]
struct PrefixEnd {
    byte:      usize,
    graphemes: usize,
    spaces:    usize,
}

fn prefix_ends(
    text: &str,
    mut includes: impl FnMut(&str) -> bool,
) -> impl Iterator<Item = PrefixEnd> {
    let mut end = PrefixEnd::default();
    text.grapheme_indices(true)
        .filter_map(move |(index, grapheme)| {
            end.byte = index + grapheme.len();
            end.graphemes += 1;
            end.spaces += grapheme
                .chars()
                .filter(|character| character.is_whitespace())
                .count();
            includes(grapheme).then_some(end)
        })
}

struct PrefixAllowance {
    last_end:      PrefixEnd,
    shaping:       f32,
    letter_shrink: f32,
    word_shrink:   f32,
}

impl PrefixAllowance {
    const fn new(style: &TextMeasure, last_end: PrefixEnd) -> Self {
        Self {
            last_end,
            shaping: style.size * SHAPING_ALLOWANCE_EM,
            letter_shrink: (-style.letter_spacing).max(0.0),
            word_shrink: (-style.word_spacing).max(0.0),
        }
    }

    fn exceeds_limit(&self, width: f32, end: PrefixEnd, limit: f32) -> bool {
        let remaining_graphemes = (self.last_end.graphemes - end.graphemes).to_f32();
        let remaining_spaces = (self.last_end.spaces - end.spaces).to_f32();
        let spacing_shrink =
            remaining_graphemes.mul_add(self.letter_shrink, remaining_spaces * self.word_shrink);
        width - self.shaping - spacing_shrink > limit
    }
}

/// Scan prefixes in order and keep the longest fit.
/// Prefer the longest fitting punctuation break when the whole word does not fit.
/// Stop if the measured width minus the possible shrink exceeds the width limit.
/// Count negative letter spacing for remaining graphemes and negative word spacing for remaining
/// spaces. Allow two em for contextual forms, kerning, and ligatures at the cut.
/// Noto Nastaliq Urdu can shrink a longer prefix by more than one em.
/// The scan can miss a longer fit if shaping shrinks the width by more than two em.
/// With non-negative spacing, stop as soon as the overflow exceeds two em.
/// With negative spacing, the total measurement count can grow quadratically.
fn fit_prefix(
    ends: &[PrefixEnd],
    max_width: f32,
    text_measure: &TextMeasure,
    preference: PrefixPreference<'_>,
    mut measure_prefix: impl FnMut(usize) -> TextDimensions,
) -> PrefixFit {
    let width_limit = fit_width_limit(max_width);
    let allowance = PrefixAllowance::new(text_measure, ends[ends.len() - 1]);
    let first_candidate = measure_prefix(0);
    let mut fit = PrefixFit::NoneFits { first_candidate };
    let mut preferred_fit = fit;
    let candidates =
        std::iter::once(first_candidate).chain((1..ends.len()).map(&mut measure_prefix));
    for (index, (end, dimensions)) in ends.iter().zip(candidates).enumerate() {
        if dimensions.width <= width_limit {
            fit = PrefixFit::Fits { index, dimensions };
            if index + 1 == ends.len() {
                return fit;
            }
            if preference.prefers(end.byte) {
                preferred_fit = fit;
            }
        } else if allowance.exceeds_limit(dimensions.width, *end, width_limit) {
            break;
        }
    }
    match preferred_fit {
        PrefixFit::Fits { .. } => preferred_fit,
        PrefixFit::NoneFits { .. } => fit,
    }
}

struct MeasuredOversizedWord<'a> {
    text:            &'a str,
    on_current_line: TextDimensions,
    on_empty_line:   TextDimensions,
}

fn append_oversized_word(
    lines: &mut Vec<WrappedLine>,
    current: &mut WrappedLine,
    oversized: MeasuredOversizedWord<'_>,
    max_width: f32,
    text_measure: &TextMeasure,
    measure: &MeasureTextFn,
) {
    let word = oversized.text;
    let grapheme_ends: Vec<PrefixEnd> = prefix_ends(word, |_| true).collect();
    let mut remaining = grapheme_ends.as_slice();
    let mut start = 0;
    while !remaining.is_empty() {
        let line_len = current.text.len();
        if line_len > 0 {
            current.text.push(' ');
        }
        let prefix_len = current.text.len();
        let fit = fit_prefix(
            remaining,
            max_width,
            text_measure,
            PrefixPreference::Punctuation { word, start },
            |index| {
                if start == 0 && index + 1 == remaining.len() {
                    return if line_len == 0 {
                        oversized.on_empty_line
                    } else {
                        oversized.on_current_line
                    };
                }
                current.text.push_str(&word[start..remaining[index].byte]);
                let dimensions = measure(&current.text, text_measure);
                current.text.truncate(prefix_len);
                dimensions
            },
        );
        let (end, width) = match fit {
            PrefixFit::Fits { index, dimensions } => (index, dimensions.width),
            PrefixFit::NoneFits { .. } if line_len > 0 => {
                current.text.truncate(line_len);
                lines.push(std::mem::take(current));
                continue;
            },
            // Keep one grapheme if no prefix fits on an empty line.
            PrefixFit::NoneFits { first_candidate } => (0, first_candidate.width),
        };

        let end_byte = remaining[end].byte;
        current.text.push_str(&word[start..end_byte]);
        current.width = width;
        start = end_byte;
        remaining = &remaining[end + 1..];
        if !remaining.is_empty() {
            lines.push(std::mem::take(current));
        }
    }
}

/// Wraps words within `max_width` at breaking whitespace.
///
/// Each newline starts a new paragraph. A word wider than `max_width` breaks at
/// preferred punctuation when possible. Other breaks use extended grapheme cluster boundaries.
#[cfg(test)]
fn wrap_text_words(
    text: &str,
    config: &TextStyle,
    max_width: f32,
    measure: &MeasureTextFn,
    font_scale: f32,
) -> WrappedText {
    wrap_words(text, config, max_width, measure, font_scale, false)
}

fn wrap_text_within_width(
    text: &str,
    config: &TextStyle,
    max_width: f32,
    measure: &MeasureTextFn,
    font_scale: f32,
) -> WrappedText {
    wrap_words(text, config, max_width, measure, font_scale, true)
}

fn wrap_words(
    text: &str,
    config: &TextStyle,
    max_width: f32,
    measure: &MeasureTextFn,
    font_scale: f32,
    recover: bool,
) -> WrappedText {
    let text_measure = config.as_measure().scaled(font_scale);
    let space_dims = measure(" ", &text_measure);
    let line_height = space_dims.line_height;
    let mut all_lines = Vec::new();

    for paragraph in text.split('\n') {
        let words = paragraph
            .split(is_breaking_whitespace)
            .filter(|word| !word.is_empty());
        let mut current = WrappedLine::default();

        for word in words {
            let displayed = displayed_word(word);
            let word = displayed.as_ref();
            let line_len = current.text.len();
            let joined = if line_len > 0 {
                current.text.push(' ');
                current.text.push_str(word);
                let dimensions = measure(&current.text, &text_measure);
                if fits_width(dimensions.width, max_width) {
                    current.width = dimensions.width;
                    continue;
                }
                current.text.truncate(line_len);
                Some(dimensions)
            } else {
                None
            };

            let on_empty_line = measure(word, &text_measure);
            if fits_width(on_empty_line.width, max_width) {
                if line_len > 0 {
                    all_lines.push(std::mem::take(&mut current));
                }
                current.text.push_str(word);
                current.width = on_empty_line.width;
            } else {
                let first = all_lines.len();
                append_oversized_word(
                    &mut all_lines,
                    &mut current,
                    MeasuredOversizedWord {
                        text: word,
                        on_current_line: joined.unwrap_or(on_empty_line),
                        on_empty_line,
                    },
                    max_width,
                    &text_measure,
                    measure,
                );
                if recover
                    && all_lines[first..]
                        .iter()
                        .chain(std::iter::once(&current))
                        .any(|line| !fits_width(line.width, max_width))
                    && let Some(lines) = fitting_word_lines(word, max_width, &text_measure, measure)
                {
                    if line_len != 0
                        && let Some(previous) = all_lines.get_mut(first)
                    {
                        previous.text.truncate(line_len);
                        previous.width = measure(&previous.text, &text_measure).width;
                    }
                    all_lines.truncate(first + usize::from(line_len != 0));
                    all_lines.extend(lines);
                    current = all_lines.pop().unwrap_or_default();
                }
            }
        }

        all_lines.push(current);
    }

    WrappedText {
        lines: all_lines,
        line_height,
    }
}

/// Recover a fitting split when the preferred breaks leave an overwide line.
fn fitting_word_lines(
    word: &str,
    max_width: f32,
    style: &TextMeasure,
    measure: &MeasureTextFn,
) -> Option<Vec<WrappedLine>> {
    let WordPartition { boundaries, cuts } =
        narrowest_partition(word, fit_width_limit(max_width), style, |part| {
            measure(part, style).width
        })?;
    let mut end = cuts.len() - 1;
    let mut lines = Vec::new();
    while end > 0 {
        let cut = cuts[end];
        lines.push(WrappedLine {
            text:  word[boundaries[cut.start].byte..boundaries[end].byte].to_owned(),
            width: cut.line_width,
        });
        end = cut.start;
    }
    lines.reverse();
    Some(lines)
}

/// Splits text at explicit `\n` characters and measures each line as a single run.
fn wrap_text_newlines(
    text: &str,
    config: &TextStyle,
    measure: &MeasureTextFn,
    font_scale: f32,
) -> WrappedText {
    let text_measure = config.as_measure().scaled(font_scale);
    let mut lines = Vec::new();
    let mut line_height = 0.0_f32;

    for line in text.split('\n') {
        let dims = measure(line, &text_measure);
        line_height = dims.line_height;
        lines.push(WrappedLine {
            text:  line.to_string(),
            width: dims.width,
        });
    }

    if lines.is_empty() {
        lines.push(WrappedLine {
            text:  String::new(),
            width: 0.0,
        });
    }

    WrappedText { lines, line_height }
}

/// Keeps a fitting grapheme prefix and appends an ellipsis.
/// An empty line keeps its height if no candidate fits.
fn truncate_text_tail(
    text: &str,
    config: &TextStyle,
    max_width: f32,
    measure: &MeasureTextFn,
    font_scale: f32,
) -> WrappedText {
    let text_measure = config.as_measure().scaled(font_scale);
    let grapheme_ends: Vec<PrefixEnd> = std::iter::once(PrefixEnd::default())
        .chain(prefix_ends(text, |grapheme| {
            !grapheme.chars().all(char::is_whitespace)
        }))
        .collect();
    let fit = fit_prefix(
        &grapheme_ends,
        max_width,
        &text_measure,
        PrefixPreference::Longest,
        |index| {
            measure(
                &format!("{}…", &text[..grapheme_ends[index].byte]),
                &text_measure,
            )
        },
    );
    let (line, line_height) = match fit {
        PrefixFit::Fits { index, dimensions } => (
            WrappedLine {
                text:  format!("{}…", &text[..grapheme_ends[index].byte]),
                width: dimensions.width,
            },
            dimensions.line_height,
        ),
        PrefixFit::NoneFits { first_candidate } => {
            (WrappedLine::default(), first_candidate.line_height)
        },
    };
    WrappedText {
        lines: vec![line],
        line_height,
    }
}

/// Re-wraps text within its resolved content width and updates its size.
///
/// Returns per-element wrapped text data (indexed by element index) and a flag
/// indicating whether any computed sizes actually changed (used to skip
/// redundant re-propagation).
///
/// Two optimizations avoid work in the common case (short text that fits):
///
/// 1. **Cached natural width** — uses the `natural_text_width` stored during
///    `initialize_leaf_sizes` instead of re-calling the measure function. If the cached width fits
///    within the element's post-sizing width, the text does not reflow and wrapping is skipped.
///
/// 2. **Parent-aware traversal** — the pass walks from the root and carries the current parent's
///    content width, avoiding a separate parent lookup table.
pub(super) fn rewrap_text_elements(
    tree: &LayoutTree,
    computed: &mut [ComputedLayout],
    measure: &MeasureTextFn,
    font_scale: f32,
) -> (Vec<Option<WrappedText>>, bool) {
    let mut wrapped = Vec::new();
    let mut any_changed = false;

    if let Some(root) = tree.root {
        let root_width = computed[root].width;
        rewrap_subtree(
            tree,
            computed,
            measure,
            font_scale,
            &mut wrapped,
            &mut any_changed,
            root,
            root_width,
        );
    }

    (wrapped, any_changed)
}

fn rewrap_subtree(
    tree: &LayoutTree,
    computed: &mut [ComputedLayout],
    measure: &MeasureTextFn,
    font_scale: f32,
    wrapped: &mut Vec<Option<WrappedText>>,
    any_changed: &mut bool,
    index: usize,
    parent_content_width: f32,
) {
    let element = &tree.elements[index];
    if let ElementContent::Text {
        ref text,
        ref config,
        ref sizing,
        ..
    } = element.content
        && let Some(result) = {
            let content_width = sizing::content_box(
                element,
                Vec2::new(computed[index].width, computed[index].height),
            )
            .size
            .x;
            let chrome =
                element.padding.horizontal() + sizing::border_inset(element, sizing::Axis::X);
            let parent_limit = (parent_content_width - chrome.max(0.0)).max(0.0);
            let available_width = content_width.min(parent_limit);
            wrapped_text_result(
                text,
                config,
                sizing,
                computed[index].natural_text_width,
                available_width,
                measure,
                font_scale,
            )
        }
    {
        apply_wrapped_text(tree, computed, wrapped, any_changed, index, result);
    }

    let children = tree.children_of(index);
    if children.is_empty() {
        return;
    }

    let child_content_width = sizing::content_box(
        element,
        Vec2::new(computed[index].width, computed[index].height),
    )
    .size
    .x;
    for &child in children {
        rewrap_subtree(
            tree,
            computed,
            measure,
            font_scale,
            wrapped,
            any_changed,
            child,
            child_content_width,
        );
    }
}

fn wrapped_text_result(
    text: &str,
    config: &TextStyle,
    sizing: &TextSizing,
    natural_width: f32,
    parent_content_width: f32,
    measure: &MeasureTextFn,
    font_scale: f32,
) -> Option<WrappedText> {
    match sizing {
        TextSizing::Natural { wrap } => match wrap {
            TextWrap::None => None,
            TextWrap::Words => {
                // Fast path: compare the cached natural text width (measured
                // once in `initialize_leaf_sizes`) against the parent's
                // content area. If the text fits and has no explicit
                // newlines, wrapping would produce one identical line — skip.
                // Uses the cached width to avoid re-calling the measure fn.
                if !text.contains('\n')
                    && !has_nonbreaking_space(text)
                    && fits_width(natural_width, parent_content_width)
                {
                    None
                } else {
                    Some(wrap_text_within_width(
                        text,
                        config,
                        parent_content_width,
                        measure,
                        font_scale,
                    ))
                }
            },
            TextWrap::Newlines => {
                // Fast path: no explicit newlines means a single line.
                if text.contains('\n') {
                    Some(wrap_text_newlines(text, config, measure, font_scale))
                } else {
                    None
                }
            },
            TextWrap::TruncateTail => {
                if !text.contains('\n') && fits_width(natural_width, parent_content_width) {
                    None
                } else {
                    Some(truncate_text_tail(
                        text.split('\n').next().unwrap_or(text),
                        config,
                        parent_content_width,
                        measure,
                        font_scale,
                    ))
                }
            },
        },
        TextSizing::MeasureAs { .. } => None,
        TextSizing::WrapAtMeasure { .. } => {
            let wrap_width = natural_width.min(parent_content_width);
            Some(wrap_text_within_width(
                text, config, wrap_width, measure, font_scale,
            ))
        },
    }
}

fn apply_wrapped_text(
    tree: &LayoutTree,
    computed: &mut [ComputedLayout],
    wrapped: &mut Vec<Option<WrappedText>>,
    any_changed: &mut bool,
    index: usize,
    result: WrappedText,
) {
    let element = &tree.elements[index];
    let old_width = computed[index].width;
    let old_height = computed[index].height;

    let max_line_width = result.lines.iter().map(|l| l.width).fold(0.0_f32, f32::max);
    let horizontal_chrome =
        element.padding.horizontal() + sizing::border_inset(element, sizing::Axis::X);
    let vertical_chrome =
        element.padding.vertical() + sizing::border_inset(element, sizing::Axis::Y);
    if element.width.is_fit()
        && !matches!(
            element.content,
            ElementContent::Text {
                sizing: TextSizing::WrapAtMeasure { .. },
                ..
            }
        )
    {
        computed[index].width = (max_line_width + horizontal_chrome)
            .clamp(element.width.min_size(), element.width.max_size());
    }

    let new_height = result
        .line_height
        .mul_add(result.lines.len().to_f32(), vertical_chrome);
    computed[index].height = new_height.clamp(element.height.min_size(), element.height.max_size());

    if (computed[index].width - old_width).abs() > f32::EPSILON
        || (computed[index].height - old_height).abs() > f32::EPSILON
    {
        *any_changed = true;
    }

    if wrapped.is_empty() {
        wrapped.resize_with(tree.len(), || None);
    }
    wrapped[index] = Some(result);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    use super::*;

    fn character_measure() -> MeasureTextFn {
        Arc::new(|text, _| TextDimensions {
            width:       text.chars().count().to_f32(),
            height:      1.0,
            line_height: 1.0,
        })
    }

    fn wrap(text: &str, max_width: f32) -> WrappedText {
        wrap_text_words(
            text,
            &TextStyle::new(1.0),
            max_width,
            &character_measure(),
            1.0,
        )
    }

    fn line_texts(wrapped: &WrappedText) -> Vec<&str> {
        wrapped
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect()
    }

    const NOTO_SANS: &[u8] = include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf");
    // DejaVu Sans 2.37 subset with Arabic shaping and the ellipsis.
    const DEJAVU_SANS_ARABIC: &[u8] = include_bytes!("fixtures/DejaVuSans-Arabic.ttf");
    // Noto Nastaliq Urdu 4.000 subset with the variable weight axis.
    const NOTO_NASTALIQ_URDU: &[u8] = include_bytes!("fixtures/NotoNastaliqUrdu-Arabic.ttf");

    fn registered_measurer(
        family: &str,
        font_data: &[u8],
    ) -> Result<(TextStyle, MeasureTextFn), String> {
        let mut fonts = crate::FontRegistry::new().map_err(|error| error.to_string())?;
        let font = fonts
            .register_font(family, font_data)
            .map_err(|error| error.to_string())?;
        let mut style = TextStyle::new(20.0);
        style.set_font_id(font.0);
        Ok((
            style,
            crate::create_parley_measurer(fonts.font_context(), fonts.family_names()),
        ))
    }

    fn assert_wrapped_lines(
        word: &str,
        width: f32,
        wrapped: &WrappedText,
        expected: &[&str],
        overwide_lines: &[usize],
    ) {
        assert_eq!(line_texts(wrapped), expected, "{word}");
        for (index, line) in wrapped.lines.iter().enumerate() {
            assert_eq!(
                line.width > width,
                overwide_lines.contains(&index),
                "{word}: {:?} measures {} at width {width}",
                line.text,
                line.width
            );
        }
    }

    fn measure_with_wide_joined_prefix() -> MeasureTextFn {
        Arc::new(|text, _| TextDimensions {
            width:       if text == "x abc" {
                6.0
            } else {
                text.chars().count().to_f32()
            },
            height:      1.0,
            line_height: 1.0,
        })
    }

    #[test]
    fn oversized_unbroken_word_wraps_without_losing_letters() -> Result<(), String> {
        let (noto_style, noto) = registered_measurer("Noto Sans", NOTO_SANS)?;
        let dejavu = registered_measurer("DejaVu Sans", DEJAVU_SANS_ARABIC)?;
        let (nastaliq_style, nastaliq) =
            registered_measurer("Noto Nastaliq Urdu", NOTO_NASTALIQ_URDU)?;
        let nastaliq_bold = (nastaliq_style.bold(), nastaliq);
        let letter_spacing = (
            noto_style.clone().with_letter_spacing(-7.0),
            Arc::clone(&noto),
        );
        let word_spacing = (noto_style.with_word_spacing(-35.0), noto);
        let scalar = (TextStyle::new(1.0), character_measure());
        let joined = (scalar.0.clone(), measure_with_wide_joined_prefix());
        for (word, width, (style, measure), expected, overwide_lines) in [
            ("abcdefghij", 5.0, &scalar, &["abcde", "fghij"][..], &[][..]),
            (
                "alpha alpha alpha",
                4.0,
                &scalar,
                &["alph", "a al", "pha", "alph", "a"][..],
                &[][..],
            ),
            (
                "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}",
                3.0,
                &scalar,
                &["e\u{301}"; 5][..],
                &[][..],
            ),
            (
                "a-\u{301}bcde",
                4.0,
                &scalar,
                &["a-\u{301}", "bcde"][..],
                &[][..],
            ),
            ("WiW", 10.5, &letter_spacing, &["Wi", "W"][..], &[1][..]),
            ("WWiW", 22.0, &letter_spacing, &["WWi", "W"][..], &[][..]),
            ("WiiW", 9.0, &letter_spacing, &["Wii", "W"][..], &[1][..]),
            (
                "WW\u{a0}iW",
                15.0,
                &word_spacing,
                &["WW i", "W"][..],
                &[1][..],
            ),
            ("بباب", 18.2, &dejavu, &["ببا", "ب"][..], &[1][..]),
            ("ݻݴض", 10.55, &nastaliq_bold, &["ݻݴ", "ض"][..], &[1][..]),
            ("x abcdef", 5.0, &joined, &["x ab", "cdef"][..], &[][..]),
        ] {
            assert_wrapped_lines(
                word,
                width,
                &wrap_text_words(word, style, width, measure, 1.0),
                expected,
                overwide_lines,
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_word_prefers_the_last_fitting_punctuation_break() -> Result<(), String> {
        let (noto_style, noto) = registered_measurer("Noto Sans", NOTO_SANS)?;
        let letter_spacing = noto_style.clone().with_letter_spacing(-7.0);
        let word_spacing = noto_style.with_word_spacing(-35.0);
        let scalar_style = TextStyle::new(1.0);
        let scalar = character_measure();
        for (word, width, style, measure, expected) in [
            (
                "hana::log",
                7.0,
                &scalar_style,
                &scalar,
                &["hana::", "log"][..],
            ),
            (
                "a-W.iiW",
                11.0,
                &letter_spacing,
                &noto,
                &["a-", "W.", "iiW"][..],
            ),
            (
                "a-W.\u{a0}iiW",
                23.0,
                &word_spacing,
                &noto,
                &["a-", "W. iiW"][..],
            ),
        ] {
            let wrapped = wrap_text_words(word, style, width, measure, 1.0);
            assert_eq!(line_texts(&wrapped), expected, "{word}");
            assert!(wrapped.lines.iter().all(|line| line.width <= width));
        }
        Ok(())
    }

    #[test]
    fn one_character_fits_on_each_line() {
        let wrapped = wrap("abcd", 1.0);

        assert_eq!(line_texts(&wrapped), ["a", "b", "c", "d"]);
        assert_eq!(wrapped.lines[0].width, 1.0);
    }

    #[test]
    fn word_wrap_too_narrow_for_one_character_keeps_each_character() {
        let wrapped = wrap("abcd", 0.5);

        assert_eq!(line_texts(&wrapped), ["a", "b", "c", "d"]);
        assert_eq!(wrapped.lines[0].width, 1.0);
        assert_eq!(wrapped.line_height, 1.0);
    }

    #[test]
    fn zero_width_wrap_measures_hex_token_in_linear_calls() -> Result<(), String> {
        let fonts = crate::FontRegistry::new().map_err(|error| error.to_string())?;
        let parley = crate::create_parley_measurer(fonts.font_context(), fonts.family_names());
        let calls = Arc::new(AtomicUsize::new(0));
        let measured_calls = Arc::clone(&calls);
        let measure: MeasureTextFn = Arc::new(move |text, style| {
            measured_calls.fetch_add(1, Ordering::Relaxed);
            parley(text, style)
        });
        let word = "0123456789abcdef".repeat(64);
        let wrapped = wrap_text_words(&word, &TextStyle::new(20.0), 0.0, &measure, 1.0);

        assert_eq!(line_texts(&wrapped).concat(), word);
        assert_eq!(wrapped.lines.len(), word.len());
        // Count the space and full word. The last three lines have fewer than four prefixes.
        assert_eq!(calls.load(Ordering::Relaxed), 4 * word.len() - 4);
        Ok(())
    }

    #[test]
    fn long_unbroken_word_stops_at_the_width_limit() {
        let grapheme_count = 1_000;
        let word = "a".repeat(grapheme_count);
        let calls = Arc::new(AtomicUsize::new(0));
        let measured_calls = Arc::clone(&calls);
        let measure: MeasureTextFn = Arc::new(move |text, style| {
            measured_calls.fetch_add(1, Ordering::Relaxed);
            let count = text.chars().count();
            TextDimensions {
                width:       match (style.letter_spacing < 0.0, count) {
                    // Two em alone cannot cover the drop from 3.0 to 0.5.
                    (true, 999) => 0.5,
                    (true, 1) => 2.0,
                    (true, _) => 3.0,
                    (false, _) => count.to_f32(),
                },
                height:      1.0,
                line_height: 1.0,
            }
        });

        // Include the space and reuse the full word's width if the scan reaches it.
        for (width, letter_spacing, line_count, expected_calls) in [
            (20.0, 0.0, 50, 2 + 49 * 23 + 20),
            (0.5, 0.0, 1_000, 2 + 998 * 3 + 2 + 1),
            (0.5, -1.0, 2, 2 + 999 + 1),
        ] {
            calls.store(0, Ordering::Relaxed);
            let style = TextStyle::new(1.0).with_letter_spacing(letter_spacing);
            let wrapped = wrap_text_words(&word, &style, width, &measure, 1.0);
            let count = calls.load(Ordering::Relaxed);
            assert_eq!(
                count, expected_calls,
                "width {width} and spacing {letter_spacing}"
            );
            assert_eq!(line_texts(&wrapped).concat(), word);
            assert_eq!(wrapped.lines.len(), line_count);
            if letter_spacing < 0.0 {
                assert_eq!(line_texts(&wrapped), [&word[..999], &word[999..]]);
            }
        }
    }

    #[test]
    fn multibyte_word_wrap_keeps_character_boundaries() {
        let wrapped = wrap("é日本é", 3.0);

        assert_eq!(line_texts(&wrapped), ["é日本", "é"]);
    }

    #[test]
    fn following_word_can_share_the_last_line_of_a_split_word() {
        let wrapped = wrap("abcdefgh x", 5.0);

        assert_eq!(line_texts(&wrapped), ["abcde", "fgh x"]);
    }

    #[test]
    fn slash_breaks_word_only_at_punctuation() {
        let wrapped = wrap("alpha/beta", 6.0);

        assert_eq!(line_texts(&wrapped), ["alpha/", "beta"]);
    }

    #[test]
    fn first_piece_joins_previous_word_when_it_fits() {
        let wrapped = wrap("a b::cdefg", 5.0);

        assert_eq!(line_texts(&wrapped), ["a b::", "cdefg"]);
    }

    #[test]
    fn fitting_words_keep_whitespace_wrap() {
        let wrapped = wrap("one two three", 7.0);

        assert_eq!(line_texts(&wrapped), ["one two", "three"]);
        assert!((wrapped.lines[0].width - 7.0).abs() < 0.001);
        assert!((wrapped.lines[1].width - 5.0).abs() < 0.001);
    }

    #[test]
    fn nonbreaking_spaces_keep_joined_words_on_one_line_and_draw_as_spaces() {
        assert_eq!(line_texts(&wrap("x Save Scene", 10.0)), ["x Save", "Scene"]);
        for joined in ["x Save\u{a0}Scene", "x Save\u{202f}Scene"] {
            let wrapped = wrap(joined, 10.0);
            assert_eq!(line_texts(&wrapped), ["x", "Save Scene"]);
            assert!(wrapped.lines.iter().all(|line| line.width <= 10.0));
        }
    }

    #[test]
    fn minimum_content_width_allows_a_break_inside_an_oversized_nonbreaking_pair() {
        let measure = character_measure();
        let style = TextStyle::new(1.0).as_measure();
        let mut widths = WrapWidthCache::default();
        for joined in ["x Save\u{a0}Scene", "x Save\u{202f}Scene"] {
            let width =
                widths.min_content_width(joined, measure(joined, &style).width, &style, &measure);
            assert!((width - 1.0).abs() < 0.001);
        }
    }

    #[test]
    fn minimum_content_width_uses_the_widest_grapheme() {
        let measure = character_measure();
        let style = TextStyle::new(1.0).as_measure();
        let mut widths = WrapWidthCache::default();
        for (text, expected) in [("short abcdefghi", 1.0), ("short abcdefghi e\u{301}", 2.0)] {
            let width =
                widths.min_content_width(text, measure(text, &style).width, &style, &measure);
            assert!((width - expected).abs() < 0.001);
        }
    }

    #[test]
    fn recovery_limits_measurements_for_a_long_word_with_an_overwide_tail() -> Result<(), String> {
        let (style, parley) = registered_measurer("Noto Sans", NOTO_SANS)?;
        let calls = Arc::new(AtomicUsize::new(0));
        let measured_calls = Arc::clone(&calls);
        let measure: MeasureTextFn = Arc::new(move |text, style| {
            measured_calls.fetch_add(1, Ordering::Relaxed);
            parley(text, style)
        });
        let count = 1_000;
        let word = format!("{}W", "i".repeat(count));
        let wrapped = wrap_text_within_width(&word, &style, 8.0, &measure, 1.0);
        assert_eq!(line_texts(&wrapped).concat(), word);
        assert_eq!(wrapped.lines.len(), count + 1);
        assert!(wrapped.lines[count].width > 8.0);
        let total_calls = calls.swap(0, Ordering::Relaxed);
        assert!(
            total_calls <= 24 * (count + 1),
            "{total_calls} measurements"
        );

        let word = format!("{}W", "\u{200b}".repeat(count));
        assert!(fitting_word_lines(&word, 8.0, &style.as_measure(), &measure).is_none());
        let recovery_calls = calls.swap(0, Ordering::Relaxed);
        assert!(
            recovery_calls <= 2 * count + 8,
            "{recovery_calls} measurements for zero-width spaces"
        );

        let word = format!("W{}", "i".repeat(count));
        assert!(fitting_word_lines(&word, 8.0, &style.as_measure(), &measure).is_none());
        let recovery_calls = calls.load(Ordering::Relaxed);
        assert!(recovery_calls <= 12, "{recovery_calls} measurements");
        Ok(())
    }

    #[test]
    fn narrow_shaped_word_stays_inside_a_right_aligned_clip() -> Result<(), String> {
        use crate::layout::El;
        use crate::layout::LayoutBuilder;
        use crate::layout::LayoutEngine;
        use crate::layout::RenderCommandKind;
        use crate::layout::Sizing;
        use crate::layout::Text;
        use crate::layout::TextAlign;

        let (style, measure) = registered_measurer("Noto Nastaliq Urdu", NOTO_NASTALIQ_URDU)?;
        let style = style.bold().with_align(TextAlign::Right);
        let whole = measure("ݻݴ", &style.as_measure()).width;
        let limit = whole + 0.25;
        let joined = measure("ہݻ", &style.as_measure()).width;
        let recovery_limit = joined + 0.25;
        assert!(measure("ݻ", &style.as_measure()).width > limit);
        assert!(measure("ݻݴا", &style.as_measure()).width > limit);
        assert!(measure("ا", &style.as_measure()).width <= limit);
        assert!(measure("ݻ", &style.as_measure()).width > recovery_limit);
        for (word, expected, limit, expected_minimum) in [
            ("ݻݴ", &["ݻݴ"][..], limit, whole),
            ("ݻݴا", &["ݻݴ", "ا"][..], limit, whole),
            ("ݻݴہݻ", &["ݻݴ", "ہݻ"][..], recovery_limit, joined),
        ] {
            let mut builder = LayoutBuilder::with_root(
                El::column()
                    .width(Sizing::fixed(limit))
                    .height(Sizing::FIT)
                    .clip(),
            );
            builder.with(
                El::column().width(Sizing::FIT).height(Sizing::FIT),
                |builder| {
                    builder.text(Text::new(word, style.clone()).wrap(TextWrap::Words));
                },
            );
            let result = LayoutEngine::new(Arc::clone(&measure)).compute(
                &builder.build(),
                limit,
                100.0,
                1.0,
            );
            assert!((result.computed[2].min_width - expected_minimum).abs() < 0.001);
            assert!(result.computed[1].width <= limit + 0.001, "{word}");
            let ink = result
                .commands
                .iter()
                .filter_map(|command| match &command.kind {
                    RenderCommandKind::Text { text, .. } => Some((text.as_str(), command.bounds)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let lines = ink.iter().map(|&(text, _)| text).collect::<Vec<_>>();
            assert_eq!(lines, expected);
            for (_, bounds) in ink {
                assert!(bounds.x >= 0.0 && bounds.x + bounds.width <= limit + 0.001);
            }
        }
        Ok(())
    }

    fn truncate(text: &str, max_width: f32) -> Option<WrappedText> {
        wrapped_text_result(
            text,
            &TextStyle::new(1.0),
            &TextSizing::wrap(TextWrap::TruncateTail),
            text.chars().count().to_f32(),
            max_width,
            &character_measure(),
            1.0,
        )
    }

    #[test]
    fn truncating_text_that_fits_keeps_the_natural_line() {
        assert!(truncate("Opaque", 6.0).is_none());
    }

    #[test]
    fn truncating_text_keeps_the_longest_fitting_prefix() {
        let wrapped = truncate("Opaque", 5.0);
        assert!(wrapped.is_some());
        let Some(wrapped) = wrapped else { return };
        assert_eq!(line_texts(&wrapped), ["Opaq…"]);
        assert!((wrapped.lines[0].width - 5.0).abs() < 1e-4);
    }

    #[test]
    fn truncating_text_preserves_graphemes_and_the_fitting_prefix() -> Result<(), String> {
        let (noto_style, noto) = registered_measurer("Noto Sans", NOTO_SANS)?;
        let (dejavu_style, dejavu) = registered_measurer("DejaVu Sans", DEJAVU_SANS_ARABIC)?;
        let (nastaliq_style, nastaliq) =
            registered_measurer("Noto Nastaliq Urdu", NOTO_NASTALIQ_URDU)?;
        let letter_spacing = noto_style.clone().with_letter_spacing(-7.0);
        let word_spacing = noto_style.with_word_spacing(-55.0);
        let scalar_style = TextStyle::new(1.0);
        let scalar = character_measure();
        for (text, width, style, measure, expected) in [
            ("é日本é", 3.0, &scalar_style, &scalar, "é日…"),
            ("👩‍💻x", 3.0, &scalar_style, &scalar, "…"),
            ("WWWiWWW", 42.0, &letter_spacing, &noto, "WWWi…"),
            ("WWiW", 30.5, &letter_spacing, &noto, "WWi…"),
            ("WWWW iWWWWW", 49.0, &word_spacing, &noto, "WWWW i…"),
            ("رد ببابهم", 63.1, &dejavu_style, &dejavu, "رد ببا…"),
            ("بےہیثاض", 59.0, &nastaliq_style, &nastaliq, "بےہیثا…"),
        ] {
            let natural_width = measure(text, &style.as_measure()).width;
            let wrapped = wrapped_text_result(
                text,
                style,
                &TextSizing::wrap(TextWrap::TruncateTail),
                natural_width,
                width,
                measure,
                1.0,
            )
            .ok_or("expected truncated text")?;
            assert_eq!(line_texts(&wrapped), [expected], "{text}");
            assert!(wrapped.lines[0].width <= width);
        }
        Ok(())
    }

    #[test]
    fn truncating_box_too_narrow_for_ellipsis_keeps_empty_line_height() {
        let wrapped = truncate("Opaque", 0.5);
        assert!(wrapped.is_some());
        let Some(wrapped) = wrapped else { return };
        assert_eq!(line_texts(&wrapped), [""]);
        assert_eq!(wrapped.lines[0].width, 0.0);
        assert_eq!(wrapped.line_height, 1.0);
    }

    #[test]
    fn truncating_box_just_wide_enough_contains_ellipsis() {
        let wrapped = truncate("Opaque", 1.0);
        assert!(wrapped.is_some());
        let Some(wrapped) = wrapped else { return };
        assert_eq!(line_texts(&wrapped), ["…"]);
        assert_eq!(wrapped.lines[0].width, 1.0);
        assert_eq!(wrapped.line_height, 1.0);
    }

    #[test]
    fn truncating_newline_uses_only_first_line_with_ellipsis() {
        let wrapped = truncate("A\nB", 3.0);
        assert!(wrapped.is_some());
        let Some(wrapped) = wrapped else { return };
        assert_eq!(line_texts(&wrapped), ["A…"]);
    }
}
