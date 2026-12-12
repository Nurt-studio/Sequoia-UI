use sequoia_reactive::Signal;
use sequoia_test::Harness;
use sequoia_ui::prelude::*;

#[test]
fn root_autofocus_field_gets_focus_on_mount() {
    let value = Signal::new(String::new());
    let h = Harness::new(TextField::new(value).autofocus(true));
    h.sync(200.0, 40.0);
    assert_eq!(h.interact().focus, h.root());
}

#[test]
fn root_field_without_autofocus_is_not_focused() {
    let value = Signal::new(String::new());
    let h = Harness::new(TextField::new(value));
    h.sync(200.0, 40.0);
    assert_eq!(h.interact().focus, None);
}

struct Switch {
    show: Signal<bool>,
}

impl View for Switch {
    fn body(&self) -> impl View + 'static {
        if self.show.get() {
            sequoia_ui::view::AnyView::new(
                TextField::new(Signal::new(String::new())).autofocus(true),
            )
        } else {
            sequoia_ui::view::AnyView::new(sequoia_ui::view::Unit)
        }
    }
}

#[test]
fn dynamically_mounted_autofocus_field_gets_focus() {
    let show = Signal::new(false);
    let h = Harness::new(Switch { show: show.clone() });
    h.sync(200.0, 80.0);
    assert_eq!(h.interact().focus, None);

    show.set(true);
    h.sync(200.0, 80.0);
    let focus = h.interact().focus.expect("autofocused field");
    assert_ne!(Some(focus), h.root());
}
