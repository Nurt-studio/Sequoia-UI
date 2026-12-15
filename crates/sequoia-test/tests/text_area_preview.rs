use std::path::PathBuf;

use sequoia_core::Color;
use sequoia_elements::TextArea;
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

#[test]
fn preview_text_area() {
    let code = Signal::new(
        "component Pos { x: f32; y: f32 }\nsystem noop {\n    query Pos\n    on FixedUpdate { Pos.x = Pos.x; }\n}\n\nsystem damage on Tick {\n    for entity in query(Health) {\n        Health.value = Health.value - 10.0\n        if Health.value <= 0.0 {\n            despawn(entity)\n        }\n    }\n}\n".to_string(),
    );
    let root = Column::new()
        .padding(10.0)
        .background(Color::hex(0x2B2B2B))
        .child(
            TextArea::new(code)
                .font_size(13.0)
                .line_height_factor(1.5)
                .padding_xy(14.0, 10.0)
                .background(Color::hex(0x1E1E1E))
                .color(Color::hex(0xD4D4D4))
                .line_numbers(true)
                .autofocus(true)
                .width(420.0)
                .height(250.0),
        );
    let opts = ExportOptions::new(440.0, 270.0)
        .scale(2.0)
        .background(Color::hex(0x2B2B2B))
        .theme(mono_theme());
    // Visual smoke test: PNG lands in `%TEMP%/sequoia-preview/`.
    let path: PathBuf = std::env::temp_dir()
        .join("sequoia-preview")
        .join("text_area_preview.png");
    let written = export_png(root, &opts, &path).unwrap();
    assert!(std::fs::metadata(&written).unwrap().len() > 0);
}
