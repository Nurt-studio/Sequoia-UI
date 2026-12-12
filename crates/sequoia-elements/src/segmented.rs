use std::rc::Rc;

use sequoia_core::{Length, Rect, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, Key, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_view::{Accessible, AccessibleRole, EventCtx, PaintCtx, Unit, View};

const PAD_X: f32 = 12.0;
const PAD_Y: f32 = 5.0;
const RADIUS: f32 = 6.0;
const INSET: f32 = 2.0;

/// Widths of the segments for the given labels.
pub fn segment_widths(
    labels: &[String],
    mut measure: impl FnMut(&str) -> f32,
    pad_x: f32,
) -> Vec<f32> {
    labels
        .iter()
        .map(|label| (measure(label) + pad_x * 2.0).max(0.0))
        .collect()
}

/// Index of the segment under `x`.
pub fn segment_at(x: f32, left: f32, widths: &[f32]) -> Option<usize> {
    let mut cursor = left;
    for (index, width) in widths.iter().enumerate() {
        if x >= cursor && x < cursor + width {
            return Some(index);
        }
        cursor += width;
    }
    None
}

/// Rounded rects for each segment inside `rect`.
pub fn segment_rects(rect: Rect, widths: &[f32]) -> Vec<Rect> {
    let mut out = Vec::with_capacity(widths.len());
    let mut x = rect.left();
    for width in widths {
        out.push(Rect::from_xywh(x, rect.top(), *width, rect.size.height));
        x += width;
    }
    out
}

/// Single-choice control rendered as one joined track.
pub struct SegmentedControl {
    options: Vec<String>,
    selected: Signal<usize>,
    on_change: Option<Rc<dyn Fn(usize)>>,
    font_size: Option<f32>,
}

impl SegmentedControl {
    pub fn new(
        options: impl IntoIterator<Item = impl Into<String>>,
        selected: Signal<usize>,
    ) -> Self {
        Self {
            options: options.into_iter().map(Into::into).collect(),
            selected,
            on_change: None,
            font_size: None,
        }
    }

    pub fn on_change(mut self, f: impl Fn(usize) + 'static) -> Self {
        self.on_change = Some(Rc::new(f));
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn selected_index(&self) -> usize {
        self.selected.get_untracked()
    }

    fn set(&self, index: usize) {
        if index >= self.options.len() || self.selected.get_untracked() == index {
            return;
        }
        self.selected.set(index);
        if let Some(f) = &self.on_change {
            f(index);
        }
    }

    fn resolved_font_size(&self, theme: &sequoia_style::Theme) -> f32 {
        self.font_size.unwrap_or(theme.font_size)
    }
}

impl View for SegmentedControl {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        !self.options.is_empty()
    }

    fn has_visual_state(&self) -> bool {
        true
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        CursorIcon::Pointer
    }

    fn keyed_children(&self) -> Option<Vec<(u64, sequoia_view::AnyView)>> {
        let _ = self.selected.get();
        Some(Vec::new())
    }

    fn layout_style(&self) -> LayoutStyle {
        LayoutStyle {
            width: Length::Fit,
            height: Length::Fit,
            ..LayoutStyle::default()
        }
    }

    fn intrinsic_size(&self, ctx: &mut LayoutCtx) -> Option<Size> {
        let size = self.font_size.unwrap_or(12.0);
        let widths = segment_widths(&self.options, |label| ctx.text_width(label, size), PAD_X);
        Some(Size::new(
            widths.iter().sum(),
            LayoutCtx::text_line_height(size) + PAD_Y * 2.0,
        ))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if ctx.phase != EventPhase::Target {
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
                let widths = segment_widths(
                    &self.options,
                    |label| ctx.text_width(label, self.font_size.unwrap_or(12.0)),
                    PAD_X,
                );
                if let Some(index) = segment_at(pos.x, ctx.rect.left(), &widths) {
                    self.set(index);
                    ctx.handled();
                }
            }
            Event::Key(key) if ctx.state.focused => {
                let current = self.selected.get_untracked();
                match key.key {
                    Key::ARROW_LEFT => self.set(current.saturating_sub(1)),
                    Key::ARROW_RIGHT => self.set((current + 1).min(self.options.len() - 1)),
                    Key::HOME => self.set(0),
                    Key::END => self.set(self.options.len() - 1),
                    _ => return,
                }
                ctx.handled();
            }
            _ => {}
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        let index = self.selected.get_untracked();
        Some(
            Accessible::new(AccessibleRole::RadioGroup, "Segmented control")
                .value(self.options.get(index).cloned().unwrap_or_default()),
        )
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let size = self.resolved_font_size(&theme);
        let rect = ctx.rect;
        if rect.is_empty() || self.options.is_empty() {
            return;
        }
        ctx.bordered_quad(rect, theme.surface, RADIUS, 1.0, theme.border);
        let widths = segment_widths(&self.options, |label| ctx.text_width(label, size), PAD_X);
        let selected = self.selected.get_untracked();
        let baseline = rect.top() + rect.size.height * 0.5 + size * 0.35;
        for (index, (label, segment)) in self
            .options
            .iter()
            .zip(segment_rects(rect, &widths))
            .enumerate()
        {
            if index == selected {
                let highlight = Rect::from_xywh(
                    segment.left() + INSET,
                    segment.top() + INSET,
                    (segment.size.width - INSET * 2.0).max(0.0),
                    (segment.size.height - INSET * 2.0).max(0.0),
                );
                ctx.quad(highlight, theme.accent, RADIUS - INSET);
            }
            let color = if index == selected {
                theme.background
            } else if ctx.state.hovered {
                theme.text
            } else {
                theme.text_secondary
            };
            let width = ctx.text_width(label, size);
            let x = segment.left() + (segment.size.width - width) * 0.5;
            ctx.draw_text(label, (x, baseline), size, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_add_the_horizontal_padding() {
        let labels = vec!["A".to_string(), "Long".to_string()];
        let widths = segment_widths(&labels, |s| s.chars().count() as f32 * 7.0, 5.0);
        assert_eq!(widths, vec![17.0, 38.0]);
    }

    #[test]
    fn segment_at_respects_edges() {
        let widths = [20.0, 30.0, 10.0];
        assert_eq!(segment_at(0.0, 0.0, &widths), Some(0));
        assert_eq!(segment_at(19.9, 0.0, &widths), Some(0));
        assert_eq!(segment_at(20.0, 0.0, &widths), Some(1));
        assert_eq!(segment_at(60.0, 0.0, &widths), None);
        assert_eq!(segment_at(-1.0, 0.0, &widths), None);
        assert_eq!(segment_at(5.0, 5.0, &widths), Some(0));
    }

    #[test]
    fn rects_tile_the_track() {
        let rect = Rect::from_xywh(10.0, 0.0, 60.0, 20.0);
        let rects = segment_rects(rect, &[20.0, 30.0, 10.0]);
        assert_eq!(rects[0], Rect::from_xywh(10.0, 0.0, 20.0, 20.0));
        assert_eq!(rects[2], Rect::from_xywh(60.0, 0.0, 10.0, 20.0));
    }
}
