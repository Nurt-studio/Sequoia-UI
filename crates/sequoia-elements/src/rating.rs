use std::rc::Rc;

use sequoia_core::{Color, Length, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, Key, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_view::{Accessible, AccessibleRole, EventCtx, FontWeight, PaintCtx, Unit, View};

/// Filled star glyph.
pub const STAR_FILLED: &str = "\u{2605}";
/// Outline star glyph.
pub const STAR_EMPTY: &str = "\u{2606}";

const DEFAULT_SIZE: f32 = 18.0;
const DEFAULT_GAP: f32 = 2.0;

/// 1-based index of the star under `x`, or `None` in a gap or outside.
pub fn star_at(x: f32, left: f32, star_px: f32, gap: f32, max: usize) -> Option<usize> {
    if max == 0 || !(star_px > 0.0) {
        return None;
    }
    let rel = x - left;
    if !rel.is_finite() || rel < 0.0 {
        return None;
    }
    let step = star_px + gap.max(0.0);
    let index = (rel / step) as usize;
    if index >= max {
        return None;
    }
    (rel - index as f32 * step <= star_px).then_some(index + 1)
}

/// Row of clickable stars bound to a `0..=max` value.
pub struct Rating {
    value: Signal<usize>,
    max: usize,
    size: f32,
    gap: f32,
    readonly: bool,
    color: Option<Color>,
    empty_color: Option<Color>,
    on_change: Option<Rc<dyn Fn(usize)>>,
}

impl Rating {
    pub fn new(value: Signal<usize>) -> Self {
        Self {
            value,
            max: 5,
            size: DEFAULT_SIZE,
            gap: DEFAULT_GAP,
            readonly: false,
            color: None,
            empty_color: None,
            on_change: None,
        }
    }

    pub fn max(mut self, max: usize) -> Self {
        self.max = max.max(1);
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        if size.is_finite() && size > 0.0 {
            self.size = size;
        }
        self
    }

    pub fn gap(mut self, gap: f32) -> Self {
        if gap.is_finite() {
            self.gap = gap.max(0.0);
        }
        self
    }

    /// Disables pointer and keyboard changes.
    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    pub fn empty_color(mut self, color: Color) -> Self {
        self.empty_color = Some(color);
        self
    }

    pub fn on_change(mut self, f: impl Fn(usize) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn value(&self) -> usize {
        self.value.get_untracked()
    }

    fn set(&self, value: usize) {
        if self.readonly {
            return;
        }
        let value = value.min(self.max);
        if self.value.get_untracked() == value {
            return;
        }
        self.value.set(value);
        if let Some(f) = &self.on_change {
            f(value);
        }
    }

    fn row_width(&self) -> f32 {
        self.max as f32 * self.size + self.max.saturating_sub(1) as f32 * self.gap
    }
}

impl View for Rating {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        !self.readonly
    }

    fn has_visual_state(&self) -> bool {
        !self.readonly
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        if self.readonly {
            CursorIcon::Default
        } else {
            CursorIcon::Pointer
        }
    }

    fn keyed_children(&self) -> Option<Vec<(u64, sequoia_view::AnyView)>> {
        let _ = self.value.get();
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
        Some(Size::new(
            self.row_width(),
            LayoutCtx::text_line_height(self.size),
        ))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if self.readonly || ctx.phase != EventPhase::Target {
            return;
        }
        match event {
            Event::Pointer(PointerEvent::Up {
                button: PointerButton::Left,
                pos,
                ..
            }) => {
                if !(ctx.state.pressed && ctx.hover_self) {
                    return;
                }
                if let Some(star) = star_at(pos.x, ctx.rect.left(), self.size, self.gap, self.max) {
                    self.set(star);
                    ctx.handled();
                }
            }
            Event::Key(key) if ctx.state.focused => {
                let current = self.value.get_untracked();
                match key.key {
                    Key::ARROW_LEFT | Key::ARROW_DOWN => self.set(current.saturating_sub(1)),
                    Key::ARROW_RIGHT | Key::ARROW_UP => self.set((current + 1).min(self.max)),
                    Key::HOME => self.set(0),
                    Key::END => self.set(self.max),
                    _ => return,
                }
                ctx.handled();
            }
            _ => {}
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        Some(
            Accessible::new(AccessibleRole::Slider, "Rating").value(format!(
                "{} of {}",
                self.value.get_untracked(),
                self.max
            )),
        )
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let value = self.value.get_untracked();
        let filled = self.color.unwrap_or(theme.accent);
        let empty = self.empty_color.unwrap_or(theme.text_secondary);
        let baseline = ctx.rect.top() + ctx.rect.size.height * 0.5 + self.size * 0.35;
        let mut x = ctx.rect.left();
        for i in 0..self.max {
            let on = i < value;
            let glyph = if on { STAR_FILLED } else { STAR_EMPTY };
            let color = if on { filled } else { empty };
            ctx.draw_text_weighted(glyph, (x, baseline), self.size, FontWeight::NORMAL, color);
            x += self.size + self.gap;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_at_hits_stars_not_gaps() {
        // 18 px stars with 2 px gaps, starting at x = 10.
        assert_eq!(star_at(10.0, 10.0, 18.0, 2.0, 5), Some(1));
        assert_eq!(star_at(27.9, 10.0, 18.0, 2.0, 5), Some(1));
        assert_eq!(star_at(28.5, 10.0, 18.0, 2.0, 5), None, "gap");
        assert_eq!(star_at(30.0, 10.0, 18.0, 2.0, 5), Some(2));
        assert_eq!(star_at(9.0, 10.0, 18.0, 2.0, 5), None);
        assert_eq!(star_at(500.0, 10.0, 18.0, 2.0, 5), None);
        assert_eq!(star_at(10.0, 10.0, 18.0, 2.0, 0), None);
    }

    #[test]
    fn set_clamps_and_updates_the_signal() {
        let value = Signal::new(0usize);
        let seen = Rc::new(std::cell::Cell::new(usize::MAX));
        let seen2 = seen.clone();
        let rating = Rating::new(value.clone())
            .max(3)
            .on_change(move |v| seen2.set(v));
        rating.set(9);
        assert_eq!(value.get_untracked(), 3);
        assert_eq!(seen.get(), 3);
        rating.set(3);
        assert_eq!(seen.get(), 3, "unchanged value does not notify");
    }
}
