use std::sync::Arc;

use bevy::math::Vec2;
use bevy::prelude::Color;
use hana_kana::ToF32;

use super::layout_engine::CapHeightMeasurement;
use super::layout_engine::CaretOffsetState;
use super::layout_engine::ComputedLayout;
use super::layout_engine::LabelAlignment;
use super::layout_engine::MeasureTextFn;
use super::layout_engine::ScrollSolveInput;
use super::layout_engine::SolvedScroll;
use super::layout_engine::SolvedScrollIndicator;
use super::layout_engine::VisibleScrollRegion;
use super::sizing;
use super::sizing::ContentBox;
use super::wrapping::WrappedLine;
use super::wrapping::WrappedText;
use crate::layout::AlignX;
use crate::layout::AlignY;
use crate::layout::BoundingBox;
use crate::layout::ChildDivider;
use crate::layout::DrawOverflow;
use crate::layout::DrawZIndex;
use crate::layout::PanelShape;
use crate::layout::PanelShapeSourceKey;
use crate::layout::ResolvedPanelShape;
use crate::layout::ScrollDrive;
use crate::layout::ScrollRestEdge;
use crate::layout::TextAlign;
use crate::layout::TextStyle;
use crate::layout::child_layout::ChildLayout;
use crate::layout::element::Element;
use crate::layout::element::ElementContent;
use crate::layout::element::LayoutTree;
use crate::layout::element::PrecomposeMode;
use crate::layout::element::ScrollAnchor;
use crate::layout::line;
use crate::layout::line::PanelShapeClipPolicy;
use crate::layout::line::PanelShapeResolveContext;
use crate::layout::render::RectangleSource;
use crate::layout::render::RenderCommand;
use crate::layout::render::RenderCommandKind;
use crate::panel::scroll::ScrollIndicatorState;
use crate::panel::scroll_view;

/// Pushes one command with its [`RenderCommand::z_index`].
fn push_command(
    commands: &mut Vec<RenderCommand>,
    bounds: BoundingBox,
    kind: RenderCommandKind,
    element_idx: usize,
    z_index: DrawZIndex,
) {
    commands.push(RenderCommand {
        bounds,
        kind,
        element_idx,
        z_index,
    });
}

#[derive(Clone, Copy)]
struct PositionStackEntry {
    index:             usize,
    x:                 f32,
    y:                 f32,
    visited:           bool,
    clip_context:      ClipContext,
    editor_row_scroll: EditorRowScroll,
    label_alignment:   LabelAlignment,
    backdrop:          ThumbBackdrop,
}

#[derive(Clone, Copy)]
enum EditorRowScroll {
    Inactive,
    AtReplacementRoot(f32),
}

#[derive(Clone, Copy)]
struct GeometryStackEntry {
    index:        usize,
    visited:      bool,
    clip_context: ClipContext,
    backdrop:     ThumbBackdrop,
}

/// The nearest background on the path from the root to an element's parent.
/// A scroll thumb takes its ink from the backdrop inside its element. The DFS
/// carries it down, so no command pass searches for a parent.
#[derive(Clone, Copy)]
enum ThumbBackdrop {
    /// No element on that path has a background.
    Unfilled,
    /// The background of the nearest element on that path that has one.
    Filled(Color),
}

impl ThumbBackdrop {
    /// The backdrop inside `element`: its own background, else this backdrop.
    const fn inside(self, element: &Element) -> Self {
        match element.background {
            Some(fill) => Self::Filled(fill),
            None => self,
        }
    }
}

/// Clip state threaded down the DFS.
///
/// `inherited` is the viewport ∩ every clipping
/// ([`ChildOverflow::clips`](crate::layout::element::ChildOverflow::clips)) ancestor, and applies
/// to owner-bound content. `scissor` is only the explicit clipping ancestors, with
/// no viewport term: line geometry that overflows a panel is not clipped to the panel viewport,
/// but is still clipped to these regions.
#[derive(Clone, Copy)]
struct ClipContext {
    inherited: BoundingBox,
    scissor:   Option<BoundingBox>,
}

impl ClipContext {
    const fn root(viewport: BoundingBox) -> Self {
        Self {
            inherited: viewport,
            scissor:   None,
        }
    }

    // Keep clip propagation out of the traversal loops, as in the plain solver.
    #[inline(never)]
    fn child(self, element: &Element, bounds: BoundingBox) -> Self {
        if element.overflow.clips() {
            let scissor_bounds = element.child_clip_bounds(bounds);
            Self {
                inherited: self
                    .inherited
                    .intersect(&scissor_bounds)
                    .unwrap_or_else(empty_clip),
                scissor:   Some(match self.scissor {
                    Some(scissor) => scissor
                        .intersect(&scissor_bounds)
                        .unwrap_or_else(empty_clip),
                    None => scissor_bounds,
                }),
            }
        } else {
            self
        }
    }
}

#[derive(Clone, Copy)]
struct ChildStackContext<'a> {
    parent:        &'a Element,
    content_box:   ContentBox,
    content_size:  Vec2,
    flow:          ChildFlow,
    scroll_offset: Vec2,
    clip_context:  ClipContext,
}

#[derive(Clone, Copy)]
enum ChildFlow {
    Row { cursor_start: f32 },
    Column { cursor_start: f32 },
    Overlay,
}

impl ChildStackContext<'_> {
    const fn child_main_size(&self, child_size: Vec2) -> f32 {
        match self.flow {
            ChildFlow::Row { .. } => child_size.x,
            ChildFlow::Column { .. } => child_size.y,
            ChildFlow::Overlay => 0.0,
        }
    }

    const fn cursor_start(&self) -> Option<f32> {
        match self.flow {
            ChildFlow::Row { cursor_start } | ChildFlow::Column { cursor_start } => {
                Some(cursor_start)
            },
            ChildFlow::Overlay => None,
        }
    }

    fn editor_row_x(&self, first_child: bool, x: f32, inherited: EditorRowScroll) -> f32 {
        if self.parent.caret_follow {
            // The field owns the record, but its replacement column and
            // validation stay fixed. Only the first editor row moves.
            x + self.scroll_offset.x
        } else if first_child {
            match inherited {
                EditorRowScroll::AtReplacementRoot(offset) => x - offset,
                EditorRowScroll::Inactive => x,
            }
        } else {
            x
        }
    }

    fn child_position(&self, origin: Vec2, cursor: f32, child_size: Vec2) -> Vec2 {
        let parent = self.parent;
        let content_origin = origin + self.content_box.origin;
        let base = content_origin - self.scroll_offset;
        let aligned_width = if parent.caret_follow {
            self.content_size.x.max(child_size.x)
        } else {
            child_size.x
        };
        // Centre alignment keeps the anchors coincident even when a child
        // overflows. Empty icon bearings can exceed a smaller control slot.
        match self.flow {
            ChildFlow::Row { .. } => {
                let cross_offset = match parent.child_layout.align_y() {
                    AlignY::Top => 0.0,
                    AlignY::Center => (self.content_box.size.y - child_size.y) * 0.5,
                    AlignY::Bottom => (self.content_box.size.y - child_size.y).max(0.0),
                };
                Vec2::new(
                    content_origin.x + (cursor - self.scroll_offset.x),
                    base.y + cross_offset,
                )
            },
            ChildFlow::Column { .. } => {
                let cross_offset = match parent.child_layout.align_x() {
                    AlignX::Left => 0.0,
                    AlignX::Center => (self.content_box.size.x - aligned_width) * 0.5,
                    AlignX::Right => (self.content_box.size.x - aligned_width).max(0.0),
                };
                Vec2::new(
                    base.x + cross_offset,
                    content_origin.y + (cursor - self.scroll_offset.y),
                )
            },
            ChildFlow::Overlay => {
                let x_offset = match parent.child_layout.align_x() {
                    AlignX::Left => 0.0,
                    AlignX::Center => (self.content_box.size.x - aligned_width) * 0.5,
                    AlignX::Right => (self.content_box.size.x - aligned_width).max(0.0),
                };
                let y_offset = match parent.child_layout.align_y() {
                    AlignY::Top => 0.0,
                    AlignY::Center => (self.content_box.size.y - child_size.y) * 0.5,
                    AlignY::Bottom => (self.content_box.size.y - child_size.y).max(0.0),
                };
                Vec2::new(base.x + x_offset, base.y + y_offset)
            },
        }
    }
}

/// Emits divider, scissor-end, scroll-thumb and border commands during the
/// up-traversal (second visit) of the DFS positioning pass.
fn emit_up_traversal_commands(
    tree: &LayoutTree,
    computed: &[ComputedLayout],
    commands: &mut Vec<RenderCommand>,
    element: &Element,
    bounds: BoundingBox,
    index: usize,
    scrolls: &[SolvedScroll],
    backdrop: ThumbBackdrop,
) {
    if let Some(divider) = element.child_layout.divider()
        && divider.width().value > 0.0
    {
        emit_child_dividers(tree, computed, commands, index, divider);
    }

    if element.overflow.clips() {
        push_command(
            commands,
            bounds,
            RenderCommandKind::ScissorEnd,
            index,
            element.z_index,
        );
        // Call emit_scroll_indicator after ScissorEnd. The view's whole-row
        // scissor can cut the thumb's round ends.
        if element.overflow.scrolls_vertically() {
            emit_scroll_indicator(
                commands,
                scrolls,
                index,
                element.z_index,
                backdrop.inside(element),
            );
        }
    }
    // The content scissor stops at the border's inner edge. The outline
    // belongs outside that scissor, while still respecting ancestor clips.
    if let Some(ref border) = element.border {
        push_command(
            commands,
            bounds,
            RenderCommandKind::Border { border: *border },
            index,
            element.z_index,
        );
    }
}

fn emit_scroll_indicator(
    commands: &mut Vec<RenderCommand>,
    scrolls: &[SolvedScroll],
    index: usize,
    z_index: DrawZIndex,
    backdrop: ThumbBackdrop,
) {
    if let Some(SolvedScroll {
        indicator:
            SolvedScrollIndicator::Shown {
                thumb_points,
                opacity,
            },
        ..
    }) = scrolls.iter().find(|scroll| scroll.element_index == index)
    {
        push_command(
            commands,
            *thumb_points,
            RenderCommandKind::Rectangle {
                color:  scroll_indicator_color(backdrop, *opacity),
                source: RectangleSource::ScrollIndicator,
            },
            index,
            z_index,
        );
    }
}

/// Resolve only for a visible thumb, while generating its layout command.
/// No fill means light ink; the root background is the panel's fill.
fn scroll_indicator_color(backdrop: ThumbBackdrop, opacity: f32) -> Color {
    let (ink, alpha) = match backdrop {
        ThumbBackdrop::Filled(fill) => {
            let linear = fill.to_linear();
            let luminance = linear
                .red
                .mul_add(0.2126, linear.green.mul_add(0.7152, linear.blue * 0.0722));
            // Linear-light blending needs more black coverage for 3:1 contrast.
            // Keep light ink below the HDR compensation table's white endpoint
            // so its fade darkens immediately instead of staying saturated.
            if luminance > 0.5 {
                (0.0, 0.75)
            } else {
                (0.8, 0.6)
            }
        },
        ThumbBackdrop::Unfilled => (0.8, 0.6),
    };
    Color::srgba(ink, ink, ink, alpha * opacity)
}

fn needs_up_traversal(element: &Element) -> bool {
    // Keep this predicate in sync with `emit_up_traversal_commands`: skipping a
    // required second visit can drop borders/dividers or unbalance scissors.
    element.border.is_some()
        || element
            .child_layout
            .divider()
            .is_some_and(|divider| divider.width().value > 0.0)
        || element.overflow.clips()
}

/// Emits background, scissor-start, and text render commands during the
/// down-traversal (first visit) of the DFS positioning pass.
fn emit_down_traversal_commands(
    commands: &mut Vec<RenderCommand>,
    element: &Element,
    wrapped: Option<&WrappedText>,
    layout: &ComputedLayout,
    index: usize,
    font_scale: f32,
    clip_context: ClipContext,
) {
    let bounds = layout.bounds;
    // Emit rectangle if background is set.
    if let Some(color) = element.background {
        push_command(
            commands,
            bounds,
            RenderCommandKind::Rectangle {
                color,
                source: RectangleSource::Background,
            },
            index,
            element.z_index,
        );
    }

    // Emit scissor start if clipping (always emit — scissor regions
    // must be balanced even when the parent is off-screen).
    // Clip to the border's inner edge — content can fill up to (but
    // not into) the border. Padding is inside this region.
    if element.overflow.clips() {
        let clip_bounds = element.child_clip_bounds(bounds);
        push_command(
            commands,
            clip_bounds,
            RenderCommandKind::ScissorStart,
            index,
            element.z_index,
        );
    }

    emit_shape_commands(commands, element, bounds, index, clip_context);

    // Emit text render commands.
    if let ElementContent::Text {
        ref config,
        ref text,
        ..
    } = element.content
    {
        emit_text_commands(
            commands,
            wrapped,
            config,
            text,
            element,
            layout,
            index,
            font_scale,
            element.z_index,
        );
    } else if let ElementContent::RichText(paragraph) = &element.content {
        emit_rich_text_commands(commands, paragraph, element, layout, index, font_scale);
    }

    if let ElementContent::Icon(ref icon) = element.content {
        push_command(
            commands,
            bounds,
            RenderCommandKind::Icon(icon.clone()),
            index,
            element.z_index,
        );
    }

    // Emit image render commands.
    if let ElementContent::Image { ref handle, tint } = element.content {
        push_command(
            commands,
            bounds,
            RenderCommandKind::Image {
                handle: handle.clone(),
                tint,
            },
            index,
            element.z_index,
        );
    }
}

// Rich paragraph scaling and Arc ownership never enter the plain emission body.
#[inline(never)]
fn emit_rich_text_commands(
    commands: &mut Vec<RenderCommand>,
    paragraph: &Arc<crate::RichParagraph>,
    element: &Element,
    layout: &ComputedLayout,
    index: usize,
    font_scale: f32,
) {
    let start = commands.len();
    let hard_lines;
    let emission_lines = if paragraph.text.contains('\n') {
        let count = paragraph.text.split('\n').count();
        hard_lines = WrappedText {
            lines:       paragraph
                .text
                .split('\n')
                .map(|text| WrappedLine {
                    text:  text.to_owned(),
                    width: layout.drawn_text_width,
                })
                .collect(),
            line_height: layout.drawn_text_height / count.to_f32(),
        };
        Some(&hard_lines)
    } else {
        None
    };
    emit_text_commands(
        commands,
        emission_lines,
        &paragraph.base,
        &paragraph.text,
        element,
        layout,
        index,
        font_scale,
        element.z_index,
    );
    let paragraph = if font_scale.to_bits() == 1.0_f32.to_bits() {
        Arc::clone(paragraph)
    } else {
        Arc::new(paragraph.scaled(font_scale))
    };
    for (line_index, command) in commands[start..].iter_mut().enumerate() {
        command.kind = RenderCommandKind::RichText {
            paragraph: Arc::clone(&paragraph),
            line_index,
        };
    }
}

fn emit_precompose_command(
    commands: &mut Vec<RenderCommand>,
    bounds: BoundingBox,
    index: usize,
    z_index: DrawZIndex,
) {
    push_command(
        commands,
        bounds,
        RenderCommandKind::PrecomposeLdr,
        index,
        z_index,
    );
}

fn emit_shape_commands(
    commands: &mut Vec<RenderCommand>,
    element: &Element,
    bounds: BoundingBox,
    index: usize,
    clip_context: ClipContext,
) {
    let Some(panel_draw) = element.draw.as_ref() else {
        return;
    };
    if panel_draw.shapes_ref().is_empty() {
        return;
    }

    let source_command_index = commands.len();
    let (clip, clip_policy) = match panel_draw.overflow_policy() {
        DrawOverflow::Clipped => (
            Some(clip_context.inherited),
            PanelShapeClipPolicy::OwnerBounds,
        ),
        DrawOverflow::Visible => (clip_context.scissor, PanelShapeClipPolicy::Inherited),
    };

    let mut shapes = Vec::new();
    for (shape_ordinal, shape) in panel_draw.shapes_ref().iter().enumerate() {
        let source_key = PanelShapeSourceKey::element(index, 0, shape_ordinal);
        let context = PanelShapeResolveContext::new(
            bounds,
            clip,
            clip_policy,
            source_command_index,
            source_key,
        );
        let resolved = match shape {
            PanelShape::Line(line) => line::resolve_panel_line(line, context),
            PanelShape::Circle(circle) => line::resolve_panel_circle(circle, context),
        };
        if let Some(resolved) = resolved {
            shapes.push(resolved);
        }
    }

    let Some(command_bounds) = line_command_bounds(&shapes) else {
        return;
    };
    push_command(
        commands,
        command_bounds,
        RenderCommandKind::PanelShapes { shapes },
        index,
        element.z_index,
    );
}

/// Emits render commands for text content (both wrapped and unwrapped).
fn emit_text_commands(
    commands: &mut Vec<RenderCommand>,
    wrapped: Option<&WrappedText>,
    config: &TextStyle,
    text: &str,
    element: &Element,
    layout: &ComputedLayout,
    index: usize,
    font_scale: f32,
    z_index: DrawZIndex,
) {
    let bounds = sizing::content_box_bounds(element, layout.bounds);
    let single_line = match layout.cap_height_metrics {
        CapHeightMeasurement::FontMetrics(metrics) => {
            metrics.shaped_line_count == 1 && wrapped.is_none_or(|wrapped| wrapped.lines.len() == 1)
        },
        CapHeightMeasurement::LineBoxFallback => false,
    };
    let cap_metrics = if single_line {
        layout.cap_height_metrics
    } else {
        CapHeightMeasurement::LineBoxFallback
    };
    // A parent centres the leaf's outer box, including any authored cap-box
    // trims. Use that same centre through Fit wrappers; fixed boxes instead
    // centre their own padded content. Multi-line blocks keep line-box rules.
    let (vertical_align, vertical_bounds) =
        if matches!(cap_metrics, CapHeightMeasurement::FontMetrics(_))
            && layout.label_alignment == LabelAlignment::ParentCapCenter
        {
            (AlignY::Center, layout.bounds)
        } else {
            (element.child_layout.align_y(), bounds)
        };
    // Render commands store font sizes in layout units, so downstream renderers
    // do not repeat the font-unit conversion. `TextStyle::scaled(1.0)` is an
    // identity transform, so a pre-scaled tree (`font_scale == 1.0`) clones the
    // config and skips the multiply.
    let scaled_config = if font_scale.to_bits() == 1.0_f32.to_bits() {
        config.clone()
    } else {
        config.scaled(font_scale)
    };

    if let Some(wrap_result) = wrapped {
        // Wrapped text: emit one command per line.
        let text_height = wrap_result.line_height * wrap_result.lines.len().to_f32();
        let first_line_y =
            line_y_for_alignment(vertical_align, vertical_bounds, text_height, cap_metrics);
        for (line_idx, line) in wrap_result.lines.iter().enumerate() {
            let line_y = wrap_result
                .line_height
                .mul_add(line_idx.to_f32(), first_line_y);
            let line_x = line_x_for_alignment(config.text_align(), bounds, line.width);
            push_command(
                commands,
                BoundingBox {
                    x:      line_x,
                    y:      line_y,
                    width:  line.width,
                    height: wrap_result.line_height,
                },
                RenderCommandKind::Text {
                    text:   line.text.clone(),
                    config: scaled_config.clone(),
                },
                index,
                z_index,
            );
        }
    } else {
        // Unwrapped text keeps the content box's alignment while drawing at
        // the visible string's own measured width. `measure_as` can reserve a
        // wider box without drawing the surrogate text.
        let drawn_width = layout.drawn_text_width;
        let drawn_height = layout.drawn_text_height;
        push_command(
            commands,
            BoundingBox {
                x:      line_x_for_alignment(config.text_align(), bounds, drawn_width),
                y:      line_y_for_alignment(
                    vertical_align,
                    vertical_bounds,
                    drawn_height,
                    cap_metrics,
                ),
                width:  drawn_width,
                height: drawn_height,
            },
            RenderCommandKind::Text {
                text:   text.to_owned(),
                config: scaled_config,
            },
            index,
            z_index,
        );
    }
}

fn line_y_for_alignment(
    align: AlignY,
    bounds: BoundingBox,
    text_height: f32,
    cap_metrics: CapHeightMeasurement,
) -> f32 {
    let extra = (bounds.height - text_height).max(0.0);
    match align {
        AlignY::Top => bounds.y,
        AlignY::Center => match cap_metrics {
            CapHeightMeasurement::LineBoxFallback => extra.mul_add(0.5, bounds.y),
            CapHeightMeasurement::FontMetrics(metrics) => f32::mul_add(
                metrics.cap_height,
                0.5,
                bounds.height.mul_add(0.5, bounds.y) - metrics.baseline,
            ),
        },
        AlignY::Bottom => bounds.y + extra,
    }
}

fn line_x_for_alignment(align: TextAlign, bounds: BoundingBox, line_width: f32) -> f32 {
    match align {
        TextAlign::Left => bounds.x,
        TextAlign::Center => (bounds.width - line_width).mul_add(0.5, bounds.x),
        TextAlign::Right => bounds.x + bounds.width - line_width,
    }
}

fn line_command_bounds(lines: &[ResolvedPanelShape]) -> Option<BoundingBox> {
    let mut iter = lines.iter();
    let first = iter.next()?.visual_bounds;
    Some(iter.fold(first, |bounds, line| {
        union_bounds(bounds, line.visual_bounds)
    }))
}

fn union_bounds(a: BoundingBox, b: BoundingBox) -> BoundingBox {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    BoundingBox {
        x:      x0,
        y:      y0,
        width:  x1 - x0,
        height: y1 - y0,
    }
}

/// Root DFS clip: the panel's own laid-out box. `size_along_axis` resolves the
/// root element to its real size during the sizing pass — content size for a
/// `Fit` panel, viewport-derived for `Grow`/`Percent`, declared size for
/// `Fixed` — so this is the correct owner-bounds clip on the very first solve,
/// before the panel's stored dimensions (`panel.width()`/`height()`) are written
/// back. A `Fit` screen panel's stored size lags one solve, but its root element
/// is already content-sized here.
const fn root_box_clip(width: f32, height: f32) -> BoundingBox {
    BoundingBox {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

const fn empty_clip() -> BoundingBox {
    BoundingBox {
        x:      0.0,
        y:      0.0,
        width:  0.0,
        height: 0.0,
    }
}

/// Text measured to find one line's height for a scrolling element's wheel
/// line pitch; any single-line glyph run yields the style's line height.
const SCROLL_LINE_PROBE_TEXT: &str = "M";

// Many rows can accumulate several f32 steps, but 0.01 points remains invisible.
const SCROLL_HEIGHT_TOLERANCE_POINTS: f32 = 0.01;

/// Collects the solved state of each scrolling parent during positioning,
/// measuring its wheel line pitch with the engine's text measurer.
pub(super) struct ScrollSolver<'a> {
    measure_text:     &'a MeasureTextFn,
    font_scale:       f32,
    solved:           Vec<SolvedScroll>,
    previous_offsets: &'a ScrollSolveInput,
}

impl<'a> ScrollSolver<'a> {
    pub(super) const fn new(
        measure_text: &'a MeasureTextFn,
        font_scale: f32,
        previous_offsets: &'a ScrollSolveInput,
    ) -> Self {
        Self {
            measure_text,
            font_scale,
            solved: Vec::new(),
            previous_offsets,
        }
    }

    pub(super) fn into_solved(self) -> Vec<SolvedScroll> { self.solved }

    /// Every vertical scroll whose content overflows gets a thumb, whatever
    /// its drive. `scroll_view::solved_thumb_look` picks the thumb's look.
    fn view_indicator<const VIEWS: bool>(
        &self,
        parent: &Element,
        element_index: usize,
        child_context: &ChildStackContext<'_>,
        border_box: BoundingBox,
    ) -> (f32, SolvedScrollIndicator) {
        // A scroll set only by `scroll_x`, such as an editor's caret field,
        // moves across; the thumb marks vertical scrolling.
        if !parent.overflow.scrolls_vertically() {
            return (0.0, SolvedScrollIndicator::Hidden);
        }
        let view = match parent.scroll_drive {
            ScrollDrive::Library(_) if VIEWS => parent
                .id
                .as_ref()
                .and_then(|id| self.previous_offsets.views.get(id)),
            ScrollDrive::Library(_) | ScrollDrive::Author => None,
        };
        let overscroll = if child_context.content_size.y > child_context.content_box.size.y {
            view.map_or(0.0, |view| view.overscroll_points)
        } else {
            0.0
        };
        let offset = child_context.scroll_offset.y - overscroll;
        let look = scroll_view::solved_thumb_look(
            self.previous_offsets,
            parent.scroll_drive,
            parent
                .id
                .as_ref()
                .or_else(|| parent.editable.as_ref().map(|field| &field.field_id)),
            element_index,
            offset,
        );
        let indicator = scroll_view::solve_indicator(
            parent.child_clip_bounds(border_box),
            child_context.content_box.size.y,
            child_context.content_size.y,
            offset,
            overscroll,
            look,
        );
        let indicator = match indicator {
            ScrollIndicatorState::Hidden => SolvedScrollIndicator::Hidden,
            ScrollIndicatorState::Shown { thumb, opacity } => SolvedScrollIndicator::Shown {
                thumb_points: thumb,
                opacity,
            },
        };
        (overscroll, indicator)
    }

    fn record<const VIEWS: bool>(
        &mut self,
        parent: &Element,
        element_index: usize,
        child_context: &ChildStackContext<'_>,
        visible_region: VisibleScrollRegion,
        border_box: BoundingBox,
    ) {
        let line = (self.measure_text)(
            SCROLL_LINE_PROBE_TEXT,
            &parent.scroll_line.measure().scaled(self.font_scale),
        );
        let gap = parent.child_layout.main_gap().map_or(0.0, |gap| gap.value);
        let (overscroll, indicator) =
            self.view_indicator::<VIEWS>(parent, element_index, child_context, border_box);
        self.solved.push(SolvedScroll {
            overscroll_points: overscroll,
            indicator,
            element_index,
            content_points: child_context.content_size,
            viewport_points: child_context.content_box.size,
            offset_points: child_context.scroll_offset - Vec2::new(0.0, overscroll),
            visible_region,
            line_pitch_points: line.line_height + gap,
        });
    }
}

/// Resolves the clamped per-axis scroll offset for a scrolling parent, returning
/// `Vec2::ZERO` for the common non-scrolling case. Each axis clamps to
/// `[0, content - viewport]`; `End`-anchored axes measure the offset from the
/// far edge so `0` pins to the bottom/right.
fn resolve_scroll_offset<const VIEWS: bool>(
    parent_el: &Element,
    max_scroll: Vec2,
    previous_offsets: &ScrollSolveInput,
) -> Vec2 {
    if VIEWS && let ScrollDrive::Library(edge) = parent_el.scroll_drive {
        let view = parent_el
            .id
            .as_ref()
            .and_then(|id| previous_offsets.views.get(id));
        let rest = match edge {
            ScrollRestEdge::Start => 0.0,
            ScrollRestEdge::End => max_scroll.y,
        };
        return Vec2::new(
            0.0,
            view.map_or(rest, |view| {
                view.offset_points.clamp(0.0, max_scroll.y)
                    + if max_scroll.y > 0.0 {
                        view.overscroll_points
                    } else {
                        0.0
                    }
            }),
        );
    }
    let caret_offset = if parent_el.caret_follow {
        match parent_el
            .editable
            .as_ref()
            .map(|field| previous_offsets.previous(&field.field_id))
        {
            Some(CaretOffsetState::Previous(offset)) => offset,
            Some(CaretOffsetState::FirstSolve) | None => 0.0,
        }
    } else {
        parent_el.scroll_offset.x
    };
    // A zero `Start` offset is a no-op; a zero `End` offset still resolves
    // (scrollback 0 pins to the end), so don't short-circuit it.
    if caret_offset == 0.0
        && parent_el.scroll_offset.y == 0.0
        && parent_el.scroll_anchor_x == ScrollAnchor::Start
        && parent_el.scroll_anchor_y == ScrollAnchor::Start
    {
        return Vec2::ZERO;
    }

    let resolve = |offset: f32, max: f32, anchor: ScrollAnchor| match anchor {
        ScrollAnchor::Start => offset.clamp(0.0, max),
        ScrollAnchor::End => (max - offset).clamp(0.0, max),
    };
    Vec2::new(
        resolve(caret_offset, max_scroll.x, parent_el.scroll_anchor_x),
        resolve(
            parent_el.scroll_offset.y,
            max_scroll.y,
            parent_el.scroll_anchor_y,
        ),
    )
}

fn child_stack_context<'a, const VIEWS: bool>(
    tree: &LayoutTree,
    parent: &'a Element,
    computed: &[ComputedLayout],
    children: &[usize],
    parent_size: Vec2,
    clip_context: ClipContext,
    previous_offsets: &ScrollSolveInput,
) -> ChildStackContext<'a> {
    let content_box = sizing::content_box(parent, parent_size);
    let flow_content_size = children_content_size(&parent.child_layout, computed, children);
    let mut child_content_size = flow_content_size;
    if parent.caret_follow {
        let mut pending = children.to_vec();
        while let Some(index) = pending.pop() {
            if tree.elements[index].caret_marker {
                child_content_size.x += tree
                    .children_of(index)
                    .first()
                    .map_or(0.0, |&child| computed[child].width);
                break;
            }
            pending.extend_from_slice(tree.children_of(index));
        }
    }
    let excess_height = child_content_size.y - content_box.size.y;
    if parent.overflow.scrolls_vertically()
        && excess_height > 0.0
        && excess_height <= SCROLL_HEIGHT_TOLERANCE_POINTS
    {
        child_content_size.y = content_box.size.y;
    }
    let max_scroll = Vec2::new(
        (child_content_size.x - content_box.size.x).max(0.0),
        (child_content_size.y - content_box.size.y).max(0.0),
    );
    let scroll_offset = resolve_scroll_offset::<VIEWS>(parent, max_scroll, previous_offsets);

    let flow = match parent.child_layout {
        ChildLayout::Row { .. } => {
            let extra_main = (content_box.size.x - child_content_size.x).max(0.0);
            let main_offset = match parent.child_layout.align_x() {
                AlignX::Left => 0.0,
                AlignX::Center => extra_main * 0.5,
                AlignX::Right => extra_main,
            };
            ChildFlow::Row {
                cursor_start: main_offset,
            }
        },
        ChildLayout::Column { .. } => {
            let extra_main = (content_box.size.y - flow_content_size.y).max(0.0);
            let main_offset = match parent.child_layout.align_y() {
                AlignY::Top => 0.0,
                AlignY::Center => extra_main * 0.5,
                AlignY::Bottom => extra_main,
            };
            ChildFlow::Column {
                cursor_start: main_offset,
            }
        },
        ChildLayout::Overlay { .. } => ChildFlow::Overlay,
    };

    ChildStackContext {
        parent,
        content_box,
        content_size: child_content_size,
        flow,
        scroll_offset,
        clip_context,
    }
}

fn children_content_size(
    child_layout: &ChildLayout,
    computed: &[ComputedLayout],
    children: &[usize],
) -> Vec2 {
    let mut content_size = Vec2::ZERO;
    let gap = child_layout.main_gap().map_or(0.0, |gap| gap.value);
    let mut preceding_gap = 0.0;
    for &idx in children {
        let child_size = Vec2::new(computed[idx].width, computed[idx].height);
        match child_layout {
            ChildLayout::Row { .. } => {
                content_size.x += preceding_gap;
                content_size.x += child_size.x;
                content_size.y = content_size.y.max(child_size.y);
            },
            ChildLayout::Column { .. } => {
                content_size.x = content_size.x.max(child_size.x);
                content_size.y += preceding_gap;
                content_size.y += child_size.y;
            },
            ChildLayout::Overlay { .. } => {
                content_size.x = content_size.x.max(child_size.x);
                content_size.y = content_size.y.max(child_size.y);
            },
        }
        preceding_gap = gap;
    }
    content_size
}

/// Whether caret visibility requires a second positioning pass in this solve.
pub(super) enum CaretOffsetCorrection {
    Unchanged,
    Corrected(ScrollSolveInput),
}

/// Compares the marked caret's solved span with its field's content box.
/// The second positioning pass applies any correction before rendering.
pub(super) fn corrected_caret_offsets(
    tree: &LayoutTree,
    computed: &[ComputedLayout],
    scrolls: &[SolvedScroll],
    previous_offsets: &ScrollSolveInput,
) -> CaretOffsetCorrection {
    let mut corrected = previous_offsets.clone();
    let mut changed = false;
    for scroll in scrolls {
        let field_index = scroll.element_index;
        let field = &tree.elements[field_index];
        if !field.caret_follow {
            continue;
        }
        let Some(id) = field.editable.as_ref().map(|editable| &editable.field_id) else {
            continue;
        };
        let mut pending = tree.children_of(field_index).to_vec();
        let mut caret = None;
        while let Some(index) = pending.pop() {
            if tree.elements[index].caret_marker {
                caret = Some(index);
                break;
            }
            pending.extend_from_slice(tree.children_of(index));
        }
        let Some(caret_index) = caret else { continue };
        let caret_index = tree
            .children_of(caret_index)
            .first()
            .copied()
            .unwrap_or(caret_index);
        let caret_bounds = computed[caret_index].bounds;
        let viewport = sizing::content_box_bounds(field, computed[field_index].bounds);
        let old = scroll.offset_points.x;
        let desired = if caret_bounds.x + caret_bounds.width > viewport.x + viewport.width {
            old + caret_bounds.x + caret_bounds.width - viewport.x - viewport.width
        } else if caret_bounds.x < viewport.x {
            old + caret_bounds.x - viewport.x
        } else {
            old
        };
        let max = (scroll.content_points.x - scroll.viewport_points.x).max(0.0);
        let desired = desired.clamp(0.0, max);
        if (desired - old).abs() > 0.001 {
            corrected.insert(id.clone(), desired);
            changed = true;
        }
    }
    if changed {
        CaretOffsetCorrection::Corrected(corrected)
    } else {
        CaretOffsetCorrection::Unchanged
    }
}

/// Whether this Fit child belongs to a vertically centred label chain.
/// A fixed-height child owns its own alignment; a Fit wrapper carries its
/// parent's choice only while it contains a single vertical group.
fn child_label_alignment(
    tree: &LayoutTree,
    parent: usize,
    inherited: LabelAlignment,
    child: usize,
) -> LabelAlignment {
    let parent_element = &tree.elements[parent];
    if tree.elements[child].height.is_fit()
        && (parent_element.child_layout.align_y() == AlignY::Center
            || (inherited == LabelAlignment::ParentCapCenter
                && parent_element.height.is_fit()
                && (!matches!(parent_element.child_layout, ChildLayout::Column { .. })
                    || tree.children_of(parent).len() == 1)))
    {
        LabelAlignment::ParentCapCenter
    } else {
        LabelAlignment::OwnContent
    }
}

/// Computes child positions from the leading edge without allocation.
/// The stack visits the first child first. Each child inherits its clip and backdrop from the
/// parent. The solver also records the scroll state for a scrolling parent.
fn push_children_to_stack<const VIEWS: bool>(
    tree: &LayoutTree,
    computed: &[ComputedLayout],
    stack: &mut Vec<PositionStackEntry>,
    scrolls: &mut ScrollSolver<'_>,
    index: usize,
    bounds: BoundingBox,
    clip_context: ClipContext,
    editor_row_scroll: EditorRowScroll,
    label_alignment: LabelAlignment,
    backdrop: ThumbBackdrop,
) {
    let children = tree.children_of(index);
    let parent_el = &tree.elements[index];
    if children.is_empty() && !parent_el.overflow.scrolls_vertically() {
        return;
    }

    let child_context = child_stack_context::<VIEWS>(
        tree,
        parent_el,
        computed,
        children,
        Vec2::new(computed[index].width, computed[index].height),
        clip_context.child(parent_el, bounds),
        scrolls.previous_offsets,
    );

    if parent_el.overflow.scrolls() {
        scrolls.record::<VIEWS>(
            parent_el,
            index,
            &child_context,
            bounds.intersect(&clip_context.inherited).map_or(
                VisibleScrollRegion::ClippedOut,
                VisibleScrollRegion::Visible,
            ),
            bounds,
        );
    }

    if children.is_empty() {
        return;
    }
    let origin = Vec2::new(bounds.x, bounds.y);
    let first_child = children[0];
    let child_backdrop = backdrop.inside(parent_el);
    let child_scroll = if parent_el.caret_follow {
        EditorRowScroll::AtReplacementRoot(child_context.scroll_offset.x)
    } else {
        EditorRowScroll::Inactive
    };
    let adjusted_x = |child_idx: usize, x: f32| {
        child_context.editor_row_x(child_idx == first_child, x, editor_row_scroll)
    };
    if let Some(start) = child_context.cursor_start() {
        // Later siblings cannot change the first child's leading edge through
        // cancellation. Reverse only the stack entries after placing forwards.
        let stack_start = stack.len();
        let gap = parent_el
            .child_layout
            .main_gap()
            .map_or(0.0, |gap| gap.value);
        let mut cursor = 0.0;
        let mut preceding_gap = 0.0;
        for &child_idx in children {
            let child_size = Vec2::new(computed[child_idx].width, computed[child_idx].height);
            cursor += preceding_gap;
            let child_position = child_context.child_position(origin, start + cursor, child_size);

            stack.push(PositionStackEntry {
                index:             child_idx,
                x:                 adjusted_x(child_idx, child_position.x),
                y:                 child_position.y,
                visited:           false,
                clip_context:      child_context.clip_context,
                editor_row_scroll: child_scroll,
                label_alignment:   child_label_alignment(tree, index, label_alignment, child_idx),
                backdrop:          child_backdrop,
            });
            cursor += child_context.child_main_size(child_size);
            preceding_gap = gap;
        }
        stack[stack_start..].reverse();
    } else {
        for &child_idx in children.iter().rev() {
            let child_size = Vec2::new(computed[child_idx].width, computed[child_idx].height);
            let child_position = child_context.child_position(origin, 0.0, child_size);

            stack.push(PositionStackEntry {
                index:             child_idx,
                x:                 adjusted_x(child_idx, child_position.x),
                y:                 child_position.y,
                visited:           false,
                clip_context:      child_context.clip_context,
                editor_row_scroll: child_scroll,
                label_alignment:   child_label_alignment(tree, index, label_alignment, child_idx),
                backdrop:          child_backdrop,
            });
        }
    }
}

/// DFS positioning pass. Computes final bounding boxes and emits render commands.
pub(super) fn position_and_render(
    tree: &LayoutTree,
    computed: &mut [ComputedLayout],
    root: usize,
    wrapped: &[Option<WrappedText>],
    font_scale: f32,
    scrolls: &mut ScrollSolver<'_>,
) -> Vec<RenderCommand> {
    if tree.contains_scroll_views() {
        position_tree::<true>(tree, computed, root, wrapped, font_scale, scrolls)
    } else {
        position_tree::<false>(tree, computed, root, wrapped, font_scale, scrolls)
    }
}

fn position_tree<const VIEWS: bool>(
    tree: &LayoutTree,
    computed: &mut [ComputedLayout],
    root: usize,
    wrapped: &[Option<WrappedText>],
    font_scale: f32,
    scrolls: &mut ScrollSolver<'_>,
) -> Vec<RenderCommand> {
    let mut commands = Vec::with_capacity(tree.len() * 2);
    let root_clip = root_box_clip(computed[root].width, computed[root].height);

    let mut stack = Vec::with_capacity(tree.len());
    stack.push(PositionStackEntry {
        index:             root,
        x:                 0.0,
        y:                 0.0,
        visited:           false,
        clip_context:      ClipContext::root(root_clip),
        editor_row_scroll: EditorRowScroll::Inactive,
        label_alignment:   LabelAlignment::OwnContent,
        backdrop:          ThumbBackdrop::Unfilled,
    });

    while let Some(entry) = stack.pop() {
        let index = entry.index;
        let element = &tree.elements[index];
        let bounds = BoundingBox {
            x:      entry.x,
            y:      entry.y,
            width:  computed[index].width,
            height: computed[index].height,
        };

        if entry.visited {
            emit_up_traversal_commands(
                tree,
                computed,
                &mut commands,
                element,
                bounds,
                index,
                &scrolls.solved,
                entry.backdrop,
            );
        } else {
            // Store the final bounding box for render-side culling and clipping.
            computed[index].bounds = bounds;
            computed[index].label_alignment = entry.label_alignment;

            if matches!(element.precompose, PrecomposeMode::Ldr) {
                emit_precompose_command(&mut commands, bounds, index, element.z_index);
            } else {
                emit_down_traversal_commands(
                    &mut commands,
                    element,
                    wrapped.get(index).and_then(Option::as_ref),
                    &computed[index],
                    index,
                    font_scale,
                    entry.clip_context,
                );

                if needs_up_traversal(element) {
                    stack.push(PositionStackEntry {
                        visited: true,
                        ..entry
                    });
                }
                push_children_to_stack::<VIEWS>(
                    tree,
                    computed,
                    &mut stack,
                    scrolls,
                    index,
                    bounds,
                    entry.clip_context,
                    entry.editor_row_scroll,
                    entry.label_alignment,
                    entry.backdrop,
                );
            }
        }
    }
    if tree.contains_whole_row_scrolls() {
        snap_whole_row_clips(tree, &mut commands);
    }
    commands
}

/// Generates render commands from already-computed element bounds.
// Keep command refresh in its caller, as on the plain layout path.
#[allow(
    clippy::inline_always,
    reason = "fixed-work profiling shows outlining this traversal adds instructions to plain command refresh"
)]
#[inline(always)]
pub(super) fn render_commands_from_geometry(
    tree: &LayoutTree,
    computed: &[ComputedLayout],
    root: usize,
    wrapped: &[Option<WrappedText>],
    font_scale: f32,
    scrolls: &[SolvedScroll],
) -> Vec<RenderCommand> {
    let mut commands = Vec::with_capacity(tree.len() * 2);
    let root_clip = root_box_clip(computed[root].bounds.width, computed[root].bounds.height);

    let mut stack = Vec::with_capacity(tree.len());
    stack.push(GeometryStackEntry {
        index:        root,
        visited:      false,
        clip_context: ClipContext::root(root_clip),
        backdrop:     ThumbBackdrop::Unfilled,
    });

    while let Some(entry) = stack.pop() {
        let index = entry.index;
        let element = &tree.elements[index];
        let bounds = computed[index].bounds;

        if entry.visited {
            emit_up_traversal_commands(
                tree,
                computed,
                &mut commands,
                element,
                bounds,
                index,
                scrolls,
                entry.backdrop,
            );
            continue;
        }

        if matches!(element.precompose, PrecomposeMode::Ldr) {
            emit_precompose_command(&mut commands, bounds, index, element.z_index);
        } else {
            emit_down_traversal_commands(
                &mut commands,
                element,
                wrapped.get(index).and_then(Option::as_ref),
                &computed[index],
                index,
                font_scale,
                entry.clip_context,
            );

            let child_clip = entry.clip_context.child(element, bounds);
            let child_backdrop = entry.backdrop.inside(element);
            if needs_up_traversal(element) {
                stack.push(GeometryStackEntry {
                    visited: true,
                    ..entry
                });
            }
            for &child_idx in tree.children_of(index).iter().rev() {
                stack.push(GeometryStackEntry {
                    index:        child_idx,
                    visited:      false,
                    clip_context: child_clip,
                    backdrop:     child_backdrop,
                });
            }
        }
    }

    if tree.contains_whole_row_scrolls() {
        snap_whole_row_clips(tree, &mut commands);
    }
    commands
}

/// Distance in tree units within which a row edge counts as on a clip edge,
/// so rounding in the layout never hides a row that fits.
const WHOLE_ROW_EDGE_TOLERANCE: f32 = 0.01;

/// Vertical extent of one drawn row inside a whole-row clip.
#[derive(Clone, Copy)]
struct RowSpan {
    top:    f32,
    bottom: f32,
}

impl RowSpan {
    const fn of(bounds: BoundingBox) -> Self {
        Self {
            top:    bounds.y,
            bottom: bounds.y + bounds.height,
        }
    }

    /// Whether this row crosses the edge at `y`, so a clip there cuts it.
    fn crosses(self, y: f32) -> bool {
        self.top < y - WHOLE_ROW_EDGE_TOLERANCE && self.bottom > y + WHOLE_ROW_EDGE_TOLERANCE
    }
}

/// Shrinks the clip of each scrolling element with a declared scroll line so
/// it shows only whole rows.
///
/// A row is one drawn piece of the clipped content: a text line, a filled or
/// bordered box, an image, an icon, a line shape or a nested clip. The top
/// edge moves down past each row it cuts, and the bottom edge moves up above
/// each row it cuts. A row taller than the clip can never show whole, so it
/// does not move an edge. Content with no clean edge keeps the full clip.
fn snap_whole_row_clips(tree: &LayoutTree, commands: &mut [RenderCommand]) {
    let mut rows = Vec::new();
    for start in 0..commands.len() {
        if !matches!(commands[start].kind, RenderCommandKind::ScissorStart)
            || !tree.elements[commands[start].element_idx].shows_whole_rows()
        {
            continue;
        }
        let clip = commands[start].bounds;
        rows.clear();
        collect_clip_rows(&commands[start + 1..], clip.height, &mut rows);
        if let Some(snapped) = whole_row_clip(clip, &rows) {
            commands[start].bounds = snapped;
        }
    }
}

/// Collects the rows drawn inside one clip, up to its matching scissor end.
fn collect_clip_rows(commands: &[RenderCommand], clip_height: f32, rows: &mut Vec<RowSpan>) {
    let mut nested_depth = 0_usize;
    let push = |rows: &mut Vec<RowSpan>, span: RowSpan| {
        if span.bottom - span.top <= clip_height + WHOLE_ROW_EDGE_TOLERANCE {
            rows.push(span);
        }
    };
    for command in commands {
        match &command.kind {
            RenderCommandKind::ScissorStart => {
                if nested_depth == 0 {
                    push(rows, RowSpan::of(command.bounds));
                }
                nested_depth += 1;
            },
            RenderCommandKind::ScissorEnd => {
                if nested_depth == 0 {
                    return;
                }
                nested_depth -= 1;
            },
            _ if nested_depth > 0 => {},
            RenderCommandKind::Rectangle {
                source: RectangleSource::ScrollIndicator,
                ..
            } => {},
            RenderCommandKind::Text { text, .. } => {
                // Text without wrapping draws its hard lines in one command.
                let line_count = text.split('\n').count().max(1);
                let line_height = command.bounds.height / line_count.to_f32();
                for line in 0..line_count {
                    let top = line_height.mul_add(line.to_f32(), command.bounds.y);
                    push(
                        rows,
                        RowSpan {
                            top,
                            bottom: top + line_height,
                        },
                    );
                }
            },
            RenderCommandKind::Rectangle { .. }
            | RenderCommandKind::Border { .. }
            | RenderCommandKind::Image { .. }
            | RenderCommandKind::Icon(_)
            | RenderCommandKind::PrecomposeLdr
            | RenderCommandKind::PanelShapes { .. }
            | RenderCommandKind::RichText { .. } => push(rows, RowSpan::of(command.bounds)),
        }
    }
}

/// The clip with its top and bottom moved so no row crosses either edge, or
/// `None` when the clip needs no change or no whole row fits.
fn whole_row_clip(clip: BoundingBox, rows: &[RowSpan]) -> Option<BoundingBox> {
    let mut top = clip.y;
    while let Some(row_bottom) = rows
        .iter()
        .filter(|row| row.crosses(top))
        .map(|row| row.bottom)
        .reduce(f32::max)
    {
        top = row_bottom;
    }
    let mut bottom = clip.y + clip.height;
    while let Some(row_top) = rows
        .iter()
        .filter(|row| row.crosses(bottom))
        .map(|row| row.top)
        .reduce(f32::min)
    {
        bottom = row_top;
    }
    let unchanged =
        top.to_bits() == clip.y.to_bits() && bottom.to_bits() == (clip.y + clip.height).to_bits();
    (!unchanged && bottom > top).then_some(BoundingBox {
        x:      clip.x,
        y:      top,
        width:  clip.width,
        height: bottom - top,
    })
}

/// Emits child-divider rectangles.
///
/// Uses children's already-computed bounds (set during DFS first visit)
/// to avoid re-computing positions.
fn emit_child_dividers(
    tree: &LayoutTree,
    computed: &[ComputedLayout],
    commands: &mut Vec<RenderCommand>,
    parent_idx: usize,
    divider: ChildDivider,
) {
    let parent = &tree.elements[parent_idx];
    let parent_bounds = computed[parent_idx].bounds;
    let children = tree.children_of(parent_idx);

    if children.len() < 2 {
        return;
    }

    let is_horizontal = match parent.child_layout {
        ChildLayout::Row { .. } => true,
        ChildLayout::Column { .. } => false,
        ChildLayout::Overlay { .. } => return,
    };
    let width = divider.width().value;
    let color = divider.color();

    // Draw a line between each pair of adjacent children.
    for (ordinal, pair) in children.windows(2).enumerate() {
        let a_bounds = computed[pair[0]].bounds;
        let b_bounds = computed[pair[1]].bounds;

        if is_horizontal {
            let midpoint = (b_bounds.x - (a_bounds.x + a_bounds.width))
                .mul_add(0.5, a_bounds.x + a_bounds.width);
            let line_x = width.mul_add(-0.5, midpoint);
            push_command(
                commands,
                BoundingBox {
                    x: line_x,
                    y: parent_bounds.y + parent.padding.top.value,
                    width,
                    height: parent_bounds.height - parent.padding.vertical(),
                },
                RenderCommandKind::Rectangle {
                    color,
                    source: RectangleSource::ChildDivider { ordinal },
                },
                parent_idx,
                parent.z_index,
            );
        } else {
            let midpoint = (b_bounds.y - (a_bounds.y + a_bounds.height))
                .mul_add(0.5, a_bounds.y + a_bounds.height);
            let line_y = width.mul_add(-0.5, midpoint);
            push_command(
                commands,
                BoundingBox {
                    x:      parent_bounds.x + parent.padding.left.value,
                    y:      line_y,
                    width:  parent_bounds.width - parent.padding.horizontal(),
                    height: width,
                },
                RenderCommandKind::Rectangle {
                    color,
                    source: RectangleSource::ChildDivider { ordinal },
                },
                parent_idx,
                parent.z_index,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bevy::color::Color;
    use bevy::math::Vec2;

    use crate::DiegeticTextMeasurer;
    use crate::PanelElementId;
    use crate::layout::AlignX;
    use crate::layout::AlignY;
    use crate::layout::Border;
    use crate::layout::BoundingBox;
    use crate::layout::El;
    use crate::layout::LayoutBuilder;
    use crate::layout::LayoutEngine;
    use crate::layout::LayoutResult;
    use crate::layout::MeasureTextFn;
    use crate::layout::Padding;
    use crate::layout::RenderCommandKind;
    use crate::layout::Sizing;
    use crate::layout::Text;
    use crate::layout::TextAlign;
    use crate::layout::TextDimensions;
    use crate::layout::TextStyle;
    use crate::layout::TextWrap;
    use crate::layout::engine::layout_engine::ScrollSolveInput;
    use crate::layout::engine::layout_engine::ScrollViewSolve;
    use crate::layout::render::RectangleSource;
    use crate::panel::scroll_view::ThumbLook;

    #[test]
    fn scroll_indicator_uses_the_nearest_fill_and_defaults_to_light_ink() -> Result<(), String> {
        for (root, ancestor, view, expected) in vec![
            (
                El::column().background(Color::WHITE),
                El::column(),
                El::column(),
                0.0,
            ),
            (
                El::column().background(Color::WHITE),
                El::column().background(Color::BLACK),
                El::column(),
                0.8,
            ),
            (
                El::column().background(Color::BLACK),
                El::column(),
                El::column().background(Color::WHITE),
                0.0,
            ),
            (El::column(), El::column(), El::column(), 0.8),
            (
                El::column().background(Color::linear_rgb(0.5, 0.5, 0.5)),
                El::column(),
                El::column(),
                0.8,
            ),
            (
                El::column().background(Color::linear_rgb(0.501, 0.501, 0.501)),
                El::column(),
                El::column(),
                0.0,
            ),
        ]
        .into_boxed_slice()
        {
            let mut builder = LayoutBuilder::with_root(root.size(100.0, 100.0));
            builder.with(ancestor.size(100.0, 100.0), |builder| {
                builder.with(view.size(100.0, 100.0).scroll_view("view"), |builder| {
                    builder.with(El::new().size(100.0, 400.0), |_| {});
                });
            });
            let measure: MeasureTextFn = Arc::new(|_, _| TextDimensions {
                width:       10.0,
                height:      10.0,
                line_height: 10.0,
            });
            let mut previous = ScrollSolveInput::default();
            previous.views.insert(
                PanelElementId::named("view"),
                ScrollViewSolve {
                    offset_points:     0.0,
                    overscroll_points: 0.0,
                },
            );
            previous
                .thumb_looks
                .insert(PanelElementId::named("view"), ThumbLook::from(0.5));
            let result = LayoutEngine::new(measure).compute_with_caret_offsets(
                &builder.build(),
                100.0,
                100.0,
                1.0,
                &previous,
            );
            let color = result
                .commands
                .iter()
                .find_map(|command| match command.kind {
                    RenderCommandKind::Rectangle {
                        source: RectangleSource::ScrollIndicator,
                        color,
                    } => Some(color.to_srgba()),
                    _ => None,
                })
                .ok_or("an active overflowing view draws its indicator")?;
            assert_near(color.red, expected);
            assert_near(color.green, expected);
            assert_near(color.blue, expected);
            // Half way through the fade the contrast share is 0.35 + 0.65 / 2.
            assert_near(color.alpha, if expected < 0.5 { 0.506_25 } else { 0.405 });
        }
        Ok(())
    }

    #[test]
    fn vertical_scroll_ignores_rounding_but_shows_a_thumb_for_one_point() {
        let engine = LayoutEngine::new(DiegeticTextMeasurer::default().measure_fn);
        let height = 100.0_f32;
        for (content, distance, draws_thumb) in
            [(height.next_up(), 0.0, false), (height + 1.0, 1.0, true)]
        {
            let mut builder = LayoutBuilder::new(100.0, height);
            builder.with(
                El::column()
                    .size(100.0, height)
                    .scroll_view_from_end("body"),
                |builder| {
                    builder.with(El::new().size(100.0, content), |_| {});
                },
            );
            let result = engine.compute(&builder.build(), 100.0, height, 1.0);
            let scroll = &result.scrolls[0];
            let expected = Vec2::new(0.0, distance);
            assert_eq!(scroll.content_points - scroll.viewport_points, expected);
            assert_eq!(scroll.offset_points, expected);
            let has_thumb = result.commands.iter().any(|command| {
                matches!(
                    command.kind,
                    RenderCommandKind::Rectangle {
                        source: RectangleSource::ScrollIndicator,
                        ..
                    }
                )
            });
            assert_eq!(has_thumb, draws_thumb);
        }
    }

    #[test]
    fn only_a_vertical_scroll_draws_a_thumb() {
        let measure: MeasureTextFn = Arc::new(|_, _| TextDimensions {
            width:       10.0,
            height:      10.0,
            line_height: 10.0,
        });
        let row_height = 20.0;
        let child_height = 3.0 * row_height;
        let thumbs = |row: El| {
            let mut builder = LayoutBuilder::new(100.0, 100.0);
            builder.with(row.size(100.0, row_height), |builder| {
                builder.with(El::new().size(200.0, child_height), |_| {});
            });
            LayoutEngine::new(Arc::clone(&measure))
                .compute(&builder.build(), 100.0, 100.0, 1.0)
                .commands
                .iter()
                .filter(|command| {
                    matches!(
                        command.kind,
                        RenderCommandKind::Rectangle {
                            source: RectangleSource::ScrollIndicator,
                            ..
                        }
                    )
                })
                .count()
        };
        assert_eq!(thumbs(El::row().scroll_x(0.0)), 0);
        assert_eq!(thumbs(El::row().scroll_y(0.0)), 1);
    }

    fn text_bounds(result: &LayoutResult) -> BoundingBox {
        let text_commands: Vec<_> = result
            .commands
            .iter()
            .filter(|command| matches!(command.kind, RenderCommandKind::Text { .. }))
            .collect();
        assert_eq!(text_commands.len(), 1);
        text_commands[0].bounds
    }

    fn assert_near(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn leading_child_stays_fixed_when_following_siblings_resize() {
        let measure: MeasureTextFn = Arc::new(|_, _| TextDimensions {
            width:       10.0,
            height:      10.0,
            line_height: 10.0,
        });
        let engine = LayoutEngine::new(measure);
        for following in [732.6469, 1798.0566] {
            let mut builder = LayoutBuilder::with_root(
                El::row()
                    .size(4000.0, 100.0)
                    .gap(18.31617)
                    .alignment(AlignX::Left, AlignY::Top),
            );
            builder.with(El::new().size(1047.0935, 50.0), |_| {});
            builder.with(El::new().size(following, 50.0), |_| {});
            let result = engine.compute(&builder.build(), 4000.0, 100.0, 1.0);
            let leading = result.computed[1].bounds;
            assert_eq!(Vec2::new(leading.x, leading.y), Vec2::ZERO);
        }
    }

    #[test]
    fn fixed_text_uses_padded_content_box_and_vertical_alignment() {
        let measure: MeasureTextFn = Arc::new(|_, _| TextDimensions {
            width:       20.0,
            height:      10.0,
            line_height: 10.0,
        });
        let mut builder = LayoutBuilder::new(100.0, 50.0);
        builder.text(
            Text::new("value", TextStyle::new(10.0)).layout(
                El::new()
                    .size(80.0, 30.0)
                    .border(Border::all(1.0, Color::WHITE))
                    .padding(Padding::new(6.0, 8.0, 3.0, 5.0))
                    .alignment(AlignX::Left, AlignY::Center),
            ),
        );
        let result = LayoutEngine::new(measure).compute(&builder.build(), 100.0, 50.0, 1.0);
        let outer = result.computed[1].bounds;
        let glyph = text_bounds(&result);
        assert_near(glyph.x, outer.x + 1.0 + 6.0);
        assert_near(
            glyph.y,
            (30.0_f32 - 2.0 - 3.0 - 5.0 - 10.0).mul_add(0.5, outer.y + 1.0 + 3.0),
        );
        assert_near(glyph.width, 20.0);
        assert_near(glyph.height, 10.0);
    }

    #[test]
    fn fit_text_includes_padding_in_its_measured_size() {
        let measure: MeasureTextFn = Arc::new(|_, _| TextDimensions {
            width:       20.0,
            height:      10.0,
            line_height: 10.0,
        });
        let mut builder = LayoutBuilder::new(100.0, 50.0);
        builder.text(
            Text::new("value", TextStyle::new(10.0)).layout(
                El::new()
                    .width(Sizing::FIT)
                    .height(Sizing::FIT)
                    .padding(Padding::new(6.0, 8.0, 3.0, 5.0)),
            ),
        );
        let result = LayoutEngine::new(measure).compute(&builder.build(), 100.0, 50.0, 1.0);
        let outer = result.computed[1].bounds;
        let glyph = text_bounds(&result);
        assert_near(outer.width, 34.0);
        assert_near(outer.height, 18.0);
        assert_near(glyph.x, outer.x + 6.0);
        assert_near(glyph.y, outer.y + 3.0);
    }

    #[test]
    fn wrapped_text_uses_padded_content_box_and_vertical_alignment() {
        let measure: MeasureTextFn = Arc::new(|text, _| TextDimensions {
            width:       text.chars().fold(0.0, |width, _| width + 5.0),
            height:      10.0,
            line_height: 10.0,
        });
        let mut builder = LayoutBuilder::new(100.0, 60.0);
        builder.text(
            Text::new("one two three", TextStyle::new(10.0))
                .wrap(TextWrap::Words)
                .layout(
                    El::new()
                        .size(40.0, 50.0)
                        .padding(Padding::all(5.0))
                        .alignment(AlignX::Left, AlignY::Center),
                ),
        );
        let result = LayoutEngine::new(measure).compute(&builder.build(), 100.0, 60.0, 1.0);
        let outer = result.computed[1].bounds;
        let lines = result
            .commands
            .iter()
            .filter(|command| matches!(command.kind, RenderCommandKind::Text { .. }))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        assert_near(lines[0].bounds.x, outer.x + 5.0);
        assert_near(lines[0].bounds.y, outer.y + 10.0);
        assert_near(lines[2].bounds.y + lines[2].bounds.height, outer.y + 40.0);
    }

    #[test]
    fn measure_as_aligns_visible_text_after_initial_measure_and_regeneration() {
        let measure: MeasureTextFn = Arc::new(|text, style| TextDimensions {
            width:       text.chars().fold(0.0, |width, _| width + style.size),
            height:      style.size,
            line_height: style.size,
        });
        let engine = LayoutEngine::new(Arc::clone(&measure));
        for (align, initial_x, updated_x) in [
            (TextAlign::Right, 10.0, 20.0),
            (TextAlign::Center, 5.0, 10.0),
        ] {
            let tree = |visible: &str| {
                let mut builder = LayoutBuilder::new(100.0, 100.0);
                builder.text(
                    Text::new(visible, TextStyle::new(10.0).with_align(align)).measure_as("100%"),
                );
                builder.build()
            };
            let mut result = engine.compute(&tree("50%"), 100.0, 100.0, 1.0);
            let initial = text_bounds(&result);
            assert_near(initial.x, initial_x);
            assert_near(initial.width, 30.0);

            let updated_tree = tree("5%");
            assert!(result.can_reuse_geometry(&updated_tree, &measure, 100.0, 100.0, 1.0));
            result.regenerate_commands(&updated_tree, &measure);
            let updated = text_bounds(&result);
            assert_near(updated.x, updated_x);
            assert_near(updated.width, 20.0);
            assert_near(result.computed[1].bounds.width, 40.0);
        }
    }
}
