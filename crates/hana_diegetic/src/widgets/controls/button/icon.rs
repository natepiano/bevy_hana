use super::Button;
use super::ButtonPaintBounds;
use super::IconMark;
use super::face;
use super::face::BORDER;
use super::face::BORDER_FOCUSED;
use super::face::TEXT;
use crate::AlignX;
use crate::AlignY;
use crate::ControlLength;
use crate::ControlMetrics;
use crate::El;
use crate::Icon;
use crate::LucideIcon;
use crate::Overlay;
use crate::PanelCoord;
use crate::PanelDraw;
use crate::PanelElementId;
use crate::PanelLine;
use crate::PanelPoint;
use crate::Sizing;
use crate::WidgetElement;

impl Button {
    /// Draws a Lucide glyph for one of several choices in a square that fits the control row.
    pub fn choice_icon<L: ControlLength>(
        mut self,
        id: impl Into<PanelElementId>,
        glyph: LucideIcon,
        mark: IconMark,
        metrics: &ControlMetrics<L>,
    ) -> El<Overlay, WidgetElement<Self>> {
        self.paint_bounds = ButtonPaintBounds::InsideLayout;
        let side = Sizing::fixed(metrics.row.height);
        let mut element = El::overlay()
            .width(side)
            .height(side)
            .alignment(AlignX::Center, AlignY::Center);
        let (rest, active) = match mark {
            IconMark::Other => (BORDER, TEXT),
            IconMark::Current => {
                element = element.draw(current_bar(metrics));
                (BORDER_FOCUSED, BORDER_FOCUSED)
            },
        };
        let face = element
            .widget(id, self)
            .with_icon(Icon::new(glyph).color(rest), metrics.label_size);
        face::icon_button_face(face, metrics, active)
    }
}

fn current_bar<L: ControlLength>(metrics: &ControlMetrics<L>) -> PanelDraw {
    const BAR_START: f32 = 0.35;
    const BAR_END: f32 = 1.0 - BAR_START;

    let point = |x| {
        PanelPoint::new(
            PanelCoord::percent(x),
            PanelCoord::end(metrics.border_width),
        )
    };
    PanelDraw::lines([PanelLine::new(point(BAR_START), point(BAR_END))
        .width(metrics.border_width)
        .color(BORDER_FOCUSED)])
}
