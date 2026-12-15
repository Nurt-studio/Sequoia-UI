use std::path::PathBuf;

use sequoia_core::Color;
use sequoia_elements::TextField;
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
    t.accent_hover = Color::hex(0xD2D2D2);
    t.accent_pressed = Color::hex(0x4A4A4A);
    t.disabled = Color::hex(0x5A5A5A);
    t
}

#[test]
fn preview_fields() {
    let filled = Signal::new("Hello".to_string());
    let empty = Signal::new(String::new());
    let root = Column::new()
        .padding(16.0)
        .gap(10.0)
        .background(Color::hex(0x2B2B2B))
        .child(TextField::new(filled.clone()).width(320.0))
        .child(
            TextField::new(filled.clone())
                .width(320.0)
                .height(20.0)
                .font_size(12.0)
                .background(Color::hex(0x212121))
                .border(1.0, Color::rgba(0.5098, 0.5098, 0.5098, 0.35))
                .radius(3.0)
                .padding_xy(6.0, 0.0),
        )
        .child(
            TextField::new(empty.clone())
                .width(320.0)
                .placeholder("Search"),
        )
        .child(
            TextField::new(filled.clone())
                .width(320.0)
                .line_color(Color::hex(0x828282)),
        );
    let opts = ExportOptions::new(352.0, 190.0)
        .scale(2.0)
        .background(Color::hex(0x2B2B2B))
        .theme(mono_theme());
    // Visual smoke test: PNG lands in `%TEMP%/sequoia-preview/`.
    let path: PathBuf = std::env::temp_dir()
        .join("sequoia-preview")
        .join("field_preview.png");
    let written = export_png(root, &opts, &path).unwrap();
    assert!(std::fs::metadata(&written).unwrap().len() > 0);
}
