//! External-client coverage for long-word sizing through a headless panel.

use bevy::prelude::App;
use bevy::prelude::Entity;
use bevy::prelude::MinimalPlugins;
use hana_diegetic::BoundingBox;
use hana_diegetic::ComputedDiegeticPanel;
use hana_diegetic::DiegeticPanel;
use hana_diegetic::DiegeticTextMeasurer;
use hana_diegetic::El;
use hana_diegetic::Fit;
use hana_diegetic::HeadlessDiegeticUiPlugin;
use hana_diegetic::LayoutBuilder;
use hana_diegetic::LayoutTree;
use hana_diegetic::Mm;
use hana_diegetic::PanelBuildError;
use hana_diegetic::RenderCommandKind;
use hana_diegetic::Sizing;
use hana_diegetic::Text;
use hana_diegetic::TextStyle;
use hana_diegetic::TextWrap;
use hana_diegetic::Unit;

const WORD: &str = "NotRequestedWithoutBreak";
const FONT_SIZE: f32 = 4.0;
const PANEL_WIDTH_MM: f32 = 20.0;
const TOLERANCE: f32 = 0.001;
const FIXED_COLUMN_INDEX: usize = 1;
const WORD_ELEMENT_INDEX: usize = 2;

fn word_tree(column_width: Sizing, panel_width_mm: f32) -> LayoutTree {
    let mut builder = LayoutBuilder::new(panel_width_mm, 200.0);
    builder.with(
        El::column().width(column_width).height(Sizing::FIT),
        |builder| {
            builder.text(Text::new(WORD, TextStyle::new(FONT_SIZE)).wrap(TextWrap::Words));
        },
    );
    builder.build()
}

fn headless_app() -> App {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .insert_resource(DiegeticTextMeasurer::default())
        .add_plugins(HeadlessDiegeticUiPlugin);
    app
}

fn word_dimensions(app: &App) -> (f32, f32) {
    let measure = &app.world().resource::<DiegeticTextMeasurer>().measure_fn;
    let style = TextStyle::new(FONT_SIZE);
    let text_measure = style.as_measure().scaled(Unit::Millimeters.to_points());
    let word = measure(WORD, &text_measure);
    (word.width, word.line_height)
}

fn measured_width(app: &App, text: &str) -> f32 {
    let measure = &app.world().resource::<DiegeticTextMeasurer>().measure_fn;
    let text_measure = TextStyle::new(FONT_SIZE)
        .as_measure()
        .scaled(Unit::Millimeters.to_points());
    measure(text, &text_measure).width
}

fn spawn_fixed_word_panel(app: &mut App, width_points: f32) -> Result<Entity, PanelBuildError> {
    let width_mm = width_points / Unit::Millimeters.to_points();
    let panel = DiegeticPanel::world()
        .size(Mm(width_mm), Fit)
        .font_unit(Unit::Millimeters)
        .with_tree(word_tree(Sizing::fixed(width_mm), width_mm))
        .build()?;
    let entity = app.world_mut().spawn(panel).id();
    app.update();
    Ok(entity)
}

fn assert_word_wrap(app: &mut App, box_width: f32) -> Result<(), String> {
    let (word_width, line_height) = word_dimensions(app);
    assert!(word_width > box_width);
    let panel = spawn_fixed_word_panel(app, box_width).map_err(|error| error.to_string())?;
    let computed = app
        .world()
        .get::<ComputedDiegeticPanel>(panel)
        .ok_or("computed word panel")?;
    let bounds = computed
        .content_bounds()
        .ok_or("word panel content bounds")?;
    assert!(bounds.width <= box_width + TOLERANCE);
    let layout = computed.layout().solved().ok_or("solved word panel")?;
    let fixed_box = layout.computed[FIXED_COLUMN_INDEX].bounds;
    assert!((fixed_box.width - box_width).abs() < TOLERANCE);
    let mut lines = Vec::new();
    let mut next_line_y = fixed_box.y;
    for command in &layout.commands {
        if command.element_idx == WORD_ELEMENT_INDEX
            && let RenderCommandKind::Text { text, .. } = &command.kind
        {
            let line = command.bounds;
            assert_line_inside_box(fixed_box, line);
            assert!((line.y - next_line_y).abs() < TOLERANCE);
            assert!((line.height - line_height).abs() < TOLERANCE);
            next_line_y += line_height;
            lines.push(text.as_str());
        }
    }
    assert!(lines.len() > 1, "expected multiple lines: {lines:?}");
    assert_eq!(lines.concat(), WORD);
    assert!((next_line_y - fixed_box.y - fixed_box.height).abs() < TOLERANCE);
    Ok(())
}

fn assert_line_inside_box(fixed_box: BoundingBox, line: BoundingBox) {
    assert!(
        line.x + TOLERANCE >= fixed_box.x,
        "line starts left of box: {line:?} in {fixed_box:?}"
    );
    assert!(
        line.x + line.width <= fixed_box.x + fixed_box.width + TOLERANCE,
        "line ends right of box: {line:?} in {fixed_box:?}"
    );
}

fn drawn_lines(computed: &ComputedDiegeticPanel) -> Vec<String> {
    let Some(layout) = computed.layout().solved() else {
        return Vec::new();
    };
    layout
        .commands
        .iter()
        .filter_map(|command| match &command.kind {
            RenderCommandKind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn oversized_unbroken_word_wraps_inside_fixed_panel() -> Result<(), String> {
    let mut app = headless_app();
    assert_word_wrap(&mut app, PANEL_WIDTH_MM * Unit::Millimeters.to_points())
}

#[test]
fn fit_panel_keeps_whole_unbroken_word_on_one_line() {
    let panel = DiegeticPanel::world()
        .size(Fit, Mm(200.0))
        .font_unit(Unit::Millimeters)
        .with_tree(word_tree(Sizing::FIT, PANEL_WIDTH_MM))
        .build();
    assert!(panel.is_ok());
    let Ok(panel) = panel else { return };
    let mut app = headless_app();
    let (word_width, line_height) = word_dimensions(&app);
    let panel = app.world_mut().spawn(panel).id();
    app.update();

    let computed = app.world().get::<ComputedDiegeticPanel>(panel);
    assert!(computed.is_some());
    let Some(computed) = computed else { return };
    let bounds = computed.content_bounds();
    assert!(bounds.is_some());
    let Some(bounds) = bounds else { return };
    assert!(bounds.width + TOLERANCE >= word_width);
    assert!((bounds.height - line_height).abs() < TOLERANCE);
    assert_eq!(drawn_lines(computed), [WORD]);
}

#[test]
fn word_wrap_keeps_letters_when_ellipsis_is_too_wide() -> Result<(), String> {
    let mut app = headless_app();
    let ellipsis_width = measured_width(&app, "…");
    let box_width = ellipsis_width - 0.25;
    assert!(box_width > measured_width(&app, "N"));
    assert_word_wrap(&mut app, box_width)
}

#[test]
fn word_wrap_keeps_letters_when_only_ellipsis_would_fit() -> Result<(), String> {
    let mut app = headless_app();
    let ellipsis_width = measured_width(&app, "…");
    let first_character_and_ellipsis_width = measured_width(&app, "N…");
    let box_width = ellipsis_width + 0.25;
    assert!(box_width < first_character_and_ellipsis_width);
    assert_word_wrap(&mut app, box_width)
}
