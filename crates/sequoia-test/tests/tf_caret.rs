use std::path::{Path, PathBuf};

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
    t.accent_pressed = Color::hex(0x4A4A4A);
    t
}

/// Visual smoke tests render into `%TEMP%/sequoia-preview/` so the PNGs
/// stay inspectable locally without hardcoding a machine-specific path.
fn preview_path(name: &str) -> PathBuf {
    std::env::temp_dir().join("sequoia-preview").join(name)
}

fn export(caret: usize, path: &Path) {
    let field = TextField::new(Signal::new("Hello".to_string()))
        .font_size(32.0)
        .padding_xy(8.0, 4.0)
        .background(Color::hex(0x1E1E1E))
        .width(220.0)
        .height(48.0)
        .autofocus(true);
    field.select_range(caret, caret);
    let root = Column::new()
        .padding(8.0)
        .background(Color::hex(0x2B2B2B))
        .child(field);
    let opts = ExportOptions::new(236.0, 64.0)
        .scale(3.0)
        .background(Color::hex(0x2B2B2B))
        .theme(mono_theme());
    let written = export_png(root, &opts, path).unwrap();
    assert!(std::fs::metadata(&written).unwrap().len() > 0);
}

#[test]
fn preview_text_field_caret() {
    export(5, &preview_path("tf_end.png"));
    export(0, &preview_path("tf_home.png"));
}
