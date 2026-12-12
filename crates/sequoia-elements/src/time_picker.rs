use std::rc::Rc;

use sequoia_core::{Length, Point, Rect, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, Key, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_view::{Accessible, AccessibleRole, EventCtx, FontWeight, PaintCtx, Unit, View};

const WIDTH: f32 = 110.0;
const HEIGHT: f32 = 32.0;

/// Which half of the picker a gesture targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeField {
    Hour,
    Minute,
}

/// Direction of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
}

/// What a click at `pos` would do: field and direction.
///
/// The top third of a column steps up, the bottom third steps down, and the
/// middle is the value label (no step).
pub fn zone_at(pos: Point, rect: Rect) -> Option<(TimeField, Step)> {
    if !rect.contains(pos) || rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        return None;
    }
    let x = (pos.x - rect.left()) / rect.size.width;
    let field = if x < 0.5 {
        TimeField::Hour
    } else {
        TimeField::Minute
    };
    let y = (pos.y - rect.top()) / rect.size.height;
    if y < 0.34 {
        Some((field, Step::Up))
    } else if y > 0.66 {
        Some((field, Step::Down))
    } else {
        None
    }
}

/// Wraps an hour into 0..=23.
pub fn wrap_hour(hour: u32, step: Step) -> u32 {
    match step {
        Step::Up => (hour + 1) % 24,
        Step::Down => (hour + 23) % 24,
    }
}

/// Wraps a minute into 0..=59.
pub fn wrap_minute(minute: u32, step: Step) -> u32 {
    match step {
        Step::Up => (minute + 1) % 60,
        Step::Down => (minute + 59) % 60,
    }
}

/// Hours and minutes stepper with arrows above and below each column.
pub struct TimePicker {
    hour: Signal<u32>,
    minute: Signal<u32>,
    on_change: Option<Rc<dyn Fn(u32, u32)>>,
    font_size: Option<f32>,
    disabled: bool,
}

impl TimePicker {
    pub fn new(hour: Signal<u32>, minute: Signal<u32>) -> Self {
        Self {
            hour,
            minute,
            on_change: None,
            font_size: None,
            disabled: false,
        }
    }

    pub fn on_change(mut self, f: impl Fn(u32, u32) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn time(&self) -> (u32, u32) {
        (self.hour.get_untracked(), self.minute.get_untracked())
    }

    fn bump(&self, field: TimeField, step: Step) {
        if self.disabled {
            return;
        }
        match field {
            TimeField::Hour => {
                let next = wrap_hour(self.hour.get_untracked(), step);
                self.hour.set(next);
            }
            TimeField::Minute => {
                let next = wrap_minute(self.minute.get_untracked(), step);
                self.minute.set(next);
            }
        }
        if let Some(f) = &self.on_change {
            f(self.hour.get_untracked(), self.minute.get_untracked());
        }
    }

    fn resolved_font_size(&self, theme: &sequoia_style::Theme) -> f32 {
        self.font_size.unwrap_or(theme.font_size + 4.0)
    }
}

impl View for TimePicker {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        !self.disabled
    }

    fn has_visual_state(&self) -> bool {
        !self.disabled
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        if self.disabled {
            CursorIcon::Default
        } else {
            CursorIcon::Pointer
        }
    }

    fn keyed_children(&self) -> Option<Vec<(u64, sequoia_view::AnyView)>> {
        let _ = self.hour.get();
        let _ = self.minute.get();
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
        Some(Size::new(WIDTH, HEIGHT))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if self.disabled || ctx.phase != EventPhase::Target {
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
                if let Some((field, step)) = zone_at(*pos, ctx.rect) {
                    self.bump(field, step);
                    ctx.handled();
                }
                ctx.request_focus();
            }
            Event::Pointer(PointerEvent::Wheel { delta, pos, .. }) => {
                if !ctx.hover_self {
                    return;
                }
                if let Some((field, _)) = zone_at(*pos, ctx.rect) {
                    let step = if delta.y >= 0.0 { Step::Up } else { Step::Down };
                    self.bump(field, step);
                    ctx.handled();
                }
            }
            Event::Key(key) if ctx.state.focused => {
                match key.key {
                    Key::ARROW_UP => self.bump(TimeField::Minute, Step::Up),
                    Key::ARROW_DOWN => self.bump(TimeField::Minute, Step::Down),
                    Key::PAGE_UP => self.bump(TimeField::Hour, Step::Up),
                    Key::PAGE_DOWN => self.bump(TimeField::Hour, Step::Down),
                    _ => return,
                }
                ctx.handled();
            }
            _ => {}
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        Some(
            Accessible::new(AccessibleRole::Group, "Time").value(format!(
                "{:02}:{:02}",
                self.hour.get_untracked(),
                self.minute.get_untracked()
            )),
        )
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let rect = ctx.rect;
        if rect.is_empty() {
            return;
        }
        let background = if self.disabled {
            theme.background
        } else {
            theme.surface
        };
        let border = if self.disabled {
            theme.disabled
        } else {
            theme.border
        };
        let text = if self.disabled {
            theme.disabled
        } else {
            theme.text
        };
        ctx.bordered_quad(rect, background, theme.radius + 2.0, 1.0, border);
        let size = self.resolved_font_size(&theme);
        let label_size = (size * 0.45).max(7.0);
        let hour = format!("{:02}", self.hour.get_untracked());
        let minute = format!("{:02}", self.minute.get_untracked());
        let baseline = rect.top() + rect.size.height * 0.5 + size * 0.35;
        let half = rect.size.width * 0.5;
        let columns = [
            (hour.as_str(), rect.left(), half),
            (minute.as_str(), rect.left() + half, half),
        ];
        for (index, (label, left, width)) in columns.iter().enumerate() {
            let center = left + width * 0.5;
            let text_w = ctx.text_width_weighted(label, size, FontWeight::MEDIUM);
            ctx.draw_text_weighted(
                label,
                (center - text_w * 0.5, baseline),
                size,
                FontWeight::MEDIUM,
                text,
            );
            for (y, glyph) in [
                (rect.top() + 3.0, "\u{25b2}"),
                (rect.bottom() - label_size - 3.0, "\u{25bc}"),
            ] {
                let w = ctx.text_width(glyph, label_size);
                ctx.draw_text(
                    glyph,
                    (center - w * 0.5, y + label_size * 0.8),
                    label_size,
                    theme.text_secondary,
                );
            }
            if index == 0 {
                ctx.draw_text_weighted(
                    ":",
                    (rect.left() + half - 3.0, baseline),
                    size,
                    FontWeight::MEDIUM,
                    theme.text_secondary,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::from_xywh(0.0, 0.0, 100.0, 30.0)
    }

    #[test]
    fn zones_split_columns_and_thirds() {
        assert_eq!(
            zone_at(Point::new(10.0, 2.0), rect()),
            Some((TimeField::Hour, Step::Up))
        );
        assert_eq!(
            zone_at(Point::new(60.0, 2.0), rect()),
            Some((TimeField::Minute, Step::Up))
        );
        assert_eq!(
            zone_at(Point::new(60.0, 28.0), rect()),
            Some((TimeField::Minute, Step::Down))
        );
        assert_eq!(zone_at(Point::new(60.0, 15.0), rect()), None, "label zone");
        assert_eq!(zone_at(Point::new(-5.0, 15.0), rect()), None);
    }

    #[test]
    fn values_wrap_in_range() {
        assert_eq!(wrap_hour(23, Step::Up), 0);
        assert_eq!(wrap_hour(0, Step::Down), 23);
        assert_eq!(wrap_minute(59, Step::Up), 0);
        assert_eq!(wrap_minute(0, Step::Down), 59);
    }
}
