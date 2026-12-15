use sequoia_input::Key;
use sequoia_test::Harness;
use sequoia_view::prelude::*;

fn menu(dismiss: Dismiss) -> OverlayEntry {
    OverlayEntry::new(Text::new("menu").size(14.0)).dismiss(dismiss)
}

fn show_menu(h: &Harness, dismiss: Dismiss) -> OverlayId {
    let id = h.overlay_show(menu(dismiss));
    h.layout(400.0, 400.0);
    h.paint();
    id
}

#[test]
fn escape_closes_topmost_escape_overlay() {
    let h = Harness::new(Unit);
    h.layout(400.0, 400.0);
    let manual = show_menu(&h, Dismiss::Manual);
    let esc = show_menu(&h, Dismiss::Escape);
    assert_eq!(h.overlay_ids().len(), 2);

    h.key(Key::ESCAPE);
    let ids = h.overlay_ids();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0], manual, "manual stays");
    assert!(!ids.contains(&esc));

    h.key(Key::ESCAPE);
    assert_eq!(h.overlay_ids().len(), 1);
}

#[test]
fn outside_click_closes_outside_overlay() {
    let h = Harness::new(Unit);
    h.layout(400.0, 400.0);

    let id = h.overlay_show(
        OverlayEntry::new(Text::new("menu").size(14.0))
            .anchor(Anchor::Rect(sequoia_core::Rect::from_xywh(
                50.0, 50.0, 100.0, 40.0,
            )))
            .placement(Placement::Cursor)
            .dismiss(Dismiss::OutsideClick),
    );
    h.layout(400.0, 400.0);
    h.paint();
    let rect = h.overlay_rect(id).expect("rect after layout");

    h.pointer_down(rect.left() + 5.0, rect.top() + 5.0);
    assert_eq!(h.overlay_ids().len(), 1);

    h.pointer_down(0.0, 0.0);
    assert!(h.overlay_ids().is_empty());
}

#[test]
fn focus_lost_closes_when_clicking_elsewhere() {
    use sequoia_elements::TextField;
    use sequoia_reactive::Signal;

    let h = Harness::new(Column::new().child(TextField::new(Signal::new(String::new()))));
    h.layout(400.0, 400.0);
    let id = show_menu(&h, Dismiss::FocusLost);
    assert_eq!(h.overlay_ids(), vec![id]);

    h.pointer_down(10.0, 10.0);
    assert!(
        h.overlay_ids().is_empty(),
        "focus outside the overlay closes"
    );
}

#[test]
fn on_dismiss_fires_once_on_escape() {
    use std::cell::Cell;
    use std::rc::Rc;

    let fired = Rc::new(Cell::new(0u32));
    let counter = fired.clone();
    let h = Harness::new(Unit);
    h.layout(400.0, 400.0);
    let id = h.overlay_show(
        OverlayEntry::new(Text::new("menu").size(14.0))
            .dismiss(Dismiss::Escape)
            .on_dismiss(move || counter.set(counter.get() + 1)),
    );
    h.layout(400.0, 400.0);
    h.paint();
    assert_eq!(h.overlay_ids(), vec![id]);

    h.key(Key::ESCAPE);
    assert_eq!(fired.get(), 1, "escape dismissal fires on_dismiss");
    assert!(h.overlay_ids().is_empty());

    h.key(Key::ESCAPE);
    assert_eq!(fired.get(), 1, "no second fire once the overlay is gone");
}

struct PopperDismissGate {
    open: sequoia_reactive::Signal<bool>,
    fired: std::rc::Rc<std::cell::Cell<u32>>,
}

impl View for PopperDismissGate {
    fn body(&self) -> impl View + 'static {
        if self.open.get() {
            let fired = self.fired.clone();
            AnyView::new(
                Popper::new(self.open.clone())
                    .anchor_rect(sequoia_core::Rect::from_xywh(100.0, 100.0, 0.0, 0.0))
                    .on_dismiss(move || fired.set(fired.get() + 1))
                    .child(Text::new("menu").size(14.0)),
            )
        } else {
            AnyView::new(Unit)
        }
    }
}

#[test]
fn popper_on_dismiss_fires_once_and_syncs_open_signal() {
    use std::cell::Cell;
    use std::rc::Rc;

    let open = sequoia_reactive::Signal::new(true);
    let fired = Rc::new(Cell::new(0u32));
    let h = Harness::new(PopperDismissGate {
        open: open.clone(),
        fired: fired.clone(),
    });
    h.layout(400.0, 400.0);
    h.paint();
    assert_eq!(h.overlay_count(), 1);

    // Outside click: the runtime fires the entry callback at dismiss time.
    h.pointer_down(0.0, 0.0);
    assert_eq!(fired.get(), 1, "outside click fires Popper on_dismiss");

    // The next paint syncs the open signal without firing again.
    h.layout(400.0, 400.0);
    h.paint();
    assert!(!open.get_untracked(), "paint syncs open=false");
    assert_eq!(h.overlay_count(), 0);
    assert_eq!(fired.get(), 1, "paint sync must not double-fire");
}

#[test]
fn manual_overlays_ignore_dismiss() {
    let h = Harness::new(Unit);
    h.layout(400.0, 400.0);
    let id = show_menu(&h, Dismiss::Manual);
    h.key(Key::ESCAPE);
    h.pointer_down(0.0, 0.0);
    assert_eq!(h.overlay_ids(), vec![id], "manual only via overlay_hide");
    assert!(h.overlay_hide(id));
    assert!(h.overlay_ids().is_empty());
}
