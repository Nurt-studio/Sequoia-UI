use std::path::{Path, PathBuf};

use sequoia_core::Color;
use sequoia_elements::{SpanAttr, StyledDoc, StyledSpan, TextArea};
use sequoia_reactive::Signal;
use sequoia_style::Theme;
use sequoia_ui::export::{ExportOptions, export_png};
use sequoia_view::prelude::*;

fn mono_theme() -> Theme {
    let mut t = Theme::dark();
    t.background = Color::hex(0x212121);
    t.surface = Color::hex(0x2B2B2B);
    t.border = Color::hex(0x828282);
    t.text = Color::hex(0xD2D2D2);
    t.text_secondary = Color::hex(0x828282);
    t.accent = Color::hex(0x828282);
    t.accent_pressed = Color::hex(0x4A4A4A);
    t
}

fn doc() -> StyledDoc {
    let text = "component Pos { x: f32; y: f32 }\nsystem noop {\n    query Pos\n}\n";
    StyledDoc {
        text: text.to_string(),
        spans: vec![
            StyledSpan::new(0, 9, SpanAttr::bold()),
            StyledSpan::new(10, 13, SpanAttr::bold()),
            StyledSpan::new(14, 15, SpanAttr::bold()),
            StyledSpan::new(18, 19, SpanAttr::bold()),
            StyledSpan::new(24, 27, SpanAttr::bold()),
        ],
    }
}

/// Visual smoke tests render into `%TEMP%/sequoia-preview/` so the PNGs
/// stay inspectable locally without hardcoding a machine-specific path.
fn preview_path(name: &str) -> PathBuf {
    std::env::temp_dir().join("sequoia-preview").join(name)
}

fn export(caret: usize, path: &Path) {
    let area = TextArea::new_styled(Signal::new(doc()))
        .font_size(13.0)
        .line_height_factor(1.5)
        .padding_xy(14.0, 10.0)
        .background(Color::hex(0x1E1E1E))
        .color(Color::hex(0xD4D4D4))
        .line_numbers(true)
        .autofocus(true)
        .width(420.0)
        .height(160.0);
    area.select_range(caret, caret);
    let root = Column::new()
        .padding(10.0)
        .background(Color::hex(0x2B2B2B))
        .child(area);
    let opts = ExportOptions::new(440.0, 180.0)
        .scale(2.0)
        .background(Color::hex(0x2B2B2B))
        .theme(mono_theme());
    let written = export_png(root, &opts, path).unwrap();
    assert!(std::fs::metadata(&written).unwrap().len() > 0);
}

#[test]
fn preview_styled_caret() {
    let end = "component Pos { x: f32; y: f32 }".chars().count();
    export(end, &preview_path("caret_end.png"));
    export(0, &preview_path("caret_home.png"));
}
