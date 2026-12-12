use std::rc::Rc;

use sequoia_core::{Length, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, Key, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_view::{Accessible, AccessibleRole, EventCtx, PaintCtx, Unit, View};

const SLOT_W: f32 = 28.0;
const SLOT_GAP: f32 = 4.0;
const SLOT_H: f32 = 26.0;
const RADIUS: f32 = 5.0;

/// One clickable slot of a pagination control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageSlot {
    /// Go one page back.
    Prev,
    /// Jump to this page (1-based).
    Page(usize),
    /// Go one page forward.
    Next,
}

/// Page numbers shown around `current`, without ellipsis entries.
///
/// Always includes the first and last page when `max` leaves room after
/// centering the current page.
pub fn page_numbers(current: usize, total: usize, max: usize) -> Vec<usize> {
    if total == 0 {
        return Vec::new();
    }
    let current = current.clamp(1, total);
    let max = max.max(1).min(total);
    if total <= max {
        return (1..=total).collect();
    }
    let mut start = current.saturating_sub(max / 2);
    if start + max > total {
        start = total + 1 - max;
    }
    let start = start.max(1);
    (start..start + max).collect()
}

/// Slots rendered for the current state, in visual order.
pub fn page_slots(current: usize, total: usize, max: usize) -> Vec<PageSlot> {
    let mut out = Vec::new();
    if total > 1 {
        out.push(PageSlot::Prev);
    }
    out.extend(
        page_numbers(current, total, max)
            .into_iter()
            .map(PageSlot::Page),
    );
    if total > 1 {
        out.push(PageSlot::Next);
    }
    out
}

/// Slot index under `x`.
pub fn slot_at(x: f32, left: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let step = SLOT_W + SLOT_GAP;
    let rel = x - left;
    if !rel.is_finite() || rel < 0.0 {
        return None;
    }
    let index = (rel / step) as usize;
    if index >= count || rel - index as f32 * step > SLOT_W {
        return None;
    }
    Some(index)
}

/// Page-number navigation control bound to a 1-based page signal.
pub struct Pagination {
    page: Signal<usize>,
    total_pages: usize,
    max_buttons: usize,
    on_change: Option<Rc<dyn Fn(usize)>>,
}

impl Pagination {
    pub fn new(page: Signal<usize>, total_pages: usize) -> Self {
        Self {
            page,
            total_pages: total_pages.max(1),
            max_buttons: 5,
            on_change: None,
        }
    }

    /// Upper bound of numeric page buttons (default 5).
    pub fn max_buttons(mut self, max: usize) -> Self {
        self.max_buttons = max.max(1);
        self
    }

    pub fn on_change(mut self, f: impl Fn(usize) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn current(&self) -> usize {
        self.page.get_untracked().clamp(1, self.total_pages)
    }

    pub fn go(&self, page: usize) {
        let page = page.clamp(1, self.total_pages);
        if self.page.get_untracked() == page {
            return;
        }
        self.page.set(page);
        if let Some(f) = &self.on_change {
            f(page);
        }
    }

    fn slots(&self) -> Vec<PageSlot> {
        page_slots(self.current(), self.total_pages, self.max_buttons)
    }
}

impl View for Pagination {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        self.total_pages > 1
    }

    fn has_visual_state(&self) -> bool {
        self.total_pages > 1
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        CursorIcon::Pointer
    }

    fn keyed_children(&self) -> Option<Vec<(u64, sequoia_view::AnyView)>> {
        let _ = self.page.get();
        Some(Vec::new())
    }

    fn layout_style(&self) -> LayoutStyle {
        LayoutStyle {
            width: Length::Fit,
            height: Length::Fit,
            ..LayoutStyle::default()
        }
    }

    fn intrinsic_size(&self, _ctx: &mut LayoutCtx) -> Option<Size> {
        let count = self.slots().len();
        Some(Size::new(
            count as f32 * SLOT_W + count.saturating_sub(1) as f32 * SLOT_GAP,
            SLOT_H,
        ))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if ctx.phase != EventPhase::Target {
            return;
        }
        let slots = self.slots();
        match event {
            Event::Pointer(PointerEvent::Up {
                button: PointerButton::Left,
                pos,
                ..
            }) => {
                if !(ctx.state.pressed && ctx.hover_self) {
                    return;
                }
                let Some(index) = slot_at(pos.x, ctx.rect.left(), slots.len()) else {
                    return;
                };
                match slots[index] {
                    PageSlot::Prev => self.go(self.current().saturating_sub(1)),
                    PageSlot::Page(page) => self.go(page),
                    PageSlot::Next => self.go(self.current() + 1),
                }
                ctx.handled();
            }
            Event::Key(key) if ctx.state.focused => {
                match key.key {
                    Key::ARROW_LEFT => self.go(self.current().saturating_sub(1)),
                    Key::ARROW_RIGHT => self.go(self.current() + 1),
                    Key::HOME => self.go(1),
                    Key::END => self.go(self.total_pages),
                    _ => return,
                }
                ctx.handled();
            }
            _ => {}
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        Some(
            Accessible::new(AccessibleRole::Group, "Pagination").value(format!(
                "Page {} of {}",
                self.current(),
                self.total_pages
            )),
        )
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let slots = self.slots();
        if slots.is_empty() {
            return;
        }
        let current = self.current();
        let size = theme.font_size;
        let baseline = ctx.rect.top() + ctx.rect.size.height * 0.5 + size * 0.35;
        for (index, slot) in slots.iter().enumerate() {
            let x = ctx.rect.left() + index as f32 * (SLOT_W + SLOT_GAP);
            let rect =
                sequoia_core::Rect::from_xywh(x, ctx.rect.top(), SLOT_W, ctx.rect.size.height);
            let active = matches!(slot, PageSlot::Page(page) if *page == current);
            let background = if active {
                theme.accent
            } else if ctx.state.hovered {
                theme.surface
            } else {
                sequoia_core::Color::TRANSPARENT
            };
            if background.a > 0.0 {
                ctx.quad(rect, background, RADIUS);
            }
            let label = match slot {
                PageSlot::Prev => "\u{2039}".to_string(),
                PageSlot::Next => "\u{203a}".to_string(),
                PageSlot::Page(page) => page.to_string(),
            };
            let color = if active {
                theme.background
            } else if matches!(slot, PageSlot::Page(_)) {
                theme.text
            } else {
                theme.text_secondary
            };
            let width = ctx.text_width(&label, size);
            ctx.draw_text(
                &label,
                (rect.left() + (SLOT_W - width) * 0.5, baseline),
                size,
                color,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keeps_current_visible_and_centered() {
        assert_eq!(page_numbers(1, 10, 5), vec![1, 2, 3, 4, 5]);
        assert_eq!(page_numbers(10, 10, 5), vec![6, 7, 8, 9, 10]);
        assert_eq!(page_numbers(6, 10, 5), vec![4, 5, 6, 7, 8]);
    }

    #[test]
    fn short_totals_list_every_page() {
        assert_eq!(page_numbers(2, 3, 5), vec![1, 2, 3]);
        assert_eq!(page_numbers(1, 1, 5), vec![1]);
        assert_eq!(page_numbers(1, 0, 5), Vec::<usize>::new());
    }

    #[test]
    fn slots_wrap_pages_with_arrows() {
        assert_eq!(
            page_slots(1, 3, 5),
            vec![
                PageSlot::Prev,
                PageSlot::Page(1),
                PageSlot::Page(2),
                PageSlot::Page(3),
                PageSlot::Next
            ]
        );
        assert_eq!(page_slots(1, 1, 5), vec![PageSlot::Page(1)]);
    }

    #[test]
    fn slot_at_matches_button_geometry() {
        assert_eq!(slot_at(0.0, 0.0, 3), Some(0));
        assert_eq!(slot_at(27.9, 0.0, 3), Some(0));
        assert_eq!(slot_at(28.5, 0.0, 3), None, "gap");
        assert_eq!(slot_at(32.0, 0.0, 3), Some(1));
        assert_eq!(slot_at(100.0, 0.0, 3), None);
    }
}
