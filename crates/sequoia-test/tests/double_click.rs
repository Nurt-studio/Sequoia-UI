use std::cell::RefCell;
use std::rc::Rc;

use sequoia_input::{PointerButton, PointerEvent};
use sequoia_test::Harness;
use sequoia_ui::prelude::*;

#[test]
fn second_quick_press_synthesizes_double_click() {
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let seen2 = seen.clone();

    let canvas = Canvas::new().on_pointer(move |_pos, event, _ctx| {
        match event {
            PointerEvent::Down { .. } => seen2.borrow_mut().push("down".into()),
            PointerEvent::DoubleClick { count, .. } => {
                seen2.borrow_mut().push(format!("double:{count}"))
            }
            PointerEvent::Up { .. } => seen2.borrow_mut().push("up".into()),
            _ => {}
        }
    });

    let h = Harness::new(canvas);
    h.layout(200.0, 200.0);

    // One click: no DoubleClick yet.
    h.pointer_down(30.0, 40.0);
    h.pointer_up(30.0, 40.0);
    assert_eq!(*seen.borrow(), vec!["down", "up"]);

    // Second quick click at the same spot: Down, then DoubleClick.
    h.pointer_down(30.0, 40.0);
    h.pointer_up(30.0, 40.0);
    assert_eq!(
        *seen.borrow(),
        vec!["down", "up", "down", "double:2", "up"]
    );
}

#[test]
fn far_apart_presses_do_not_double_click() {
    let seen: Rc<RefCell<Vec<PointerEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let seen2 = seen.clone();

    let canvas = Canvas::new().on_pointer(move |_pos, event, _ctx| {
        seen2.borrow_mut().push(*event);
    });

    let h = Harness::new(canvas);
    h.layout(400.0, 400.0);

    h.pointer_down_at(10.0, 10.0, PointerButton::Left);
    h.pointer_up_at(10.0, 10.0, PointerButton::Left);
    // 100px away: outside DOUBLE_CLICK_MAX_DISTANCE.
    h.pointer_down_at(110.0, 10.0, PointerButton::Left);
    h.pointer_up_at(110.0, 10.0, PointerButton::Left);

    assert!(
        seen.borrow()
            .iter()
            .all(|e| !matches!(e, PointerEvent::DoubleClick { .. }))
    );
}
