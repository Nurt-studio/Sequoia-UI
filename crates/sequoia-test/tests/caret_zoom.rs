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

/// Visual smoke tests render into `%TEMP%/sequoia-preview/` so the PNGs
/// stay inspectable locally without hardcoding a machine-specific path.
fn preview_path(name: &str) -> PathBuf {
    std::env::temp_dir().join("sequoia-preview").join(name)
}

fn export(caret: usize, path: &Path) {
    let doc = StyledDoc {
        text: "abc mg\nxy".to_string(),
        spans: vec![StyledSpan::new(0, 3, SpanAttr::bold())],
    };
    let area = TextArea::new_styled(Signal::new(doc))
        .font_size(32.0)
        .line_height_factor(1.5)
        .padding_xy(12.0, 8.0)
        .background(Color::hex(0x1E1E1E))
        .color(Color::hex(0xD4D4D4))
        .autofocus(true)
        .width(220.0)
        .height(120.0);
    area.select_range(caret, caret);
    let root = Column::new()
        .padding(8.0)
        .background(Color::hex(0x2B2B2B))
        .child(area);
    let opts = ExportOptions::new(236.0, 136.0)
        .scale(3.0)
        .background(Color::hex(0x2B2B2B))
        .theme(mono_theme());
    let written = export_png(root, &opts, path).unwrap();
    assert!(std::fs::metadata(&written).unwrap().len() > 0);
}

#[test]
fn preview_caret_zoom() {
    export(5, &preview_path("caret_zoom.png"));
}
