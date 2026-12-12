use sequoia_reactive::Environment;
use sequoia_test::Harness;
use sequoia_ui::prelude::*;

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000000" d="M4 4h16v16H4z"/></svg>"##;

fn harness_with_registry(view: impl View + 'static) -> Harness {
    let h = Harness::new(view);
    let env = Environment::new();
    env.provide(sequoia_ui::assets::AssetRegistry::new());
    h.runtime().set_environment(env);
    h
}

#[test]
fn icon_svg_renders_without_app_registration() {
    let h = harness_with_registry(Button::icon_svg("box", SVG));
    let stats = h.paint_stats(100.0, 100.0);
    assert!(
        stats.glyphs >= 1,
        "inline SVG icon must rasterize: {stats:?}"
    );
}

#[test]
fn unregistered_named_icon_renders_nothing() {
    let h = harness_with_registry(Button::icon("definitely-not-registered"));
    let stats = h.paint_stats(100.0, 100.0);
    assert_eq!(stats.glyphs, 0);
}
