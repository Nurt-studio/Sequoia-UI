use std::rc::Rc;

use sequoia_core::{Length, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_view::{Accessible, AccessibleRole, EventCtx, PaintCtx, Unit, View};

const GAP: f32 = 6.0;

/// One entry of a [`Breadcrumb`].
#[derive(Clone)]
pub struct Crumb {
    label: String,
    on_click: Option<Rc<dyn Fn()>>,
}

impl Crumb {
    /// Plain, non-interactive entry.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            on_click: None,
        }
    }

    /// Entry that runs `f` when clicked.
    pub fn link(label: impl Into<String>, f: impl Fn() + 'static) -> Self {
        Self::new(label).on_click(f)
    }

    pub fn on_click(mut self, f: impl Fn() + 'static) -> Self {
        self.on_click = Some(Rc::new(f));
        self
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn clickable(&self) -> bool {
        self.on_click.is_some()
    }
}

/// Left offsets of each crumb given their widths.
pub fn crumb_offsets(widths: &[f32], separator_width: f32, gap: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(widths.len());
    let mut x = 0.0;
    for (index, width) in widths.iter().enumerate() {
        if index > 0 {
            x += separator_width + gap * 2.0;
        }
        out.push(x);
        x += width;
    }
    out
}

/// Index of the crumb containing `x`.
pub fn crumb_at(x: f32, left: f32, offsets: &[f32], widths: &[f32]) -> Option<usize> {
    offsets
        .iter()
        .zip(widths)
        .position(|(offset, width)| x >= left + offset && x < left + offset + width)
}

/// Path of entries separated by a glyph, typically shown above a page.
#[derive(Clone)]
pub struct Breadcrumb {
    items: Vec<Crumb>,
    separator: String,
    font_size: Option<f32>,
}

impl Default for Breadcrumb {
    fn default() -> Self {
        Self::new()
    }
}

impl Breadcrumb {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            separator: "/".to_string(),
            font_size: None,
        }
    }

    pub fn item(mut self, label: impl Into<String>) -> Self {
        self.items.push(Crumb::new(label));
        self
    }

    pub fn link(mut self, label: impl Into<String>, f: impl Fn() + 'static) -> Self {
        self.items.push(Crumb::link(label, f));
        self
    }

    pub fn crumb(mut self, crumb: Crumb) -> Self {
        self.items.push(crumb);
        self
    }

    pub fn separator(mut self, separator: impl Into<String>) -> Self {
        self.separator = separator.into();
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    fn size(&self, theme: &sequoia_style::Theme) -> f32 {
        self.font_size.unwrap_or(theme.font_size)
    }

    fn widths(&self, mut measure: impl FnMut(&str) -> f32) -> Vec<f32> {
        self.items.iter().map(|c| measure(&c.label)).collect()
    }
}

impl View for Breadcrumb {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        CursorIcon::Default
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
        let widths = self.widths(|label| ctx.text_width(label, size));
        let sep = ctx.text_width(&self.separator, size);
        let offsets = crumb_offsets(&widths, sep, GAP);
        let width = offsets
            .last()
            .zip(widths.last())
            .map(|(offset, w)| offset + w)
            .unwrap_or(0.0);
        Some(Size::new(width, LayoutCtx::text_line_height(size)))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if ctx.phase != EventPhase::Target {
            return;
        }
        let Event::Pointer(PointerEvent::Up {
            button: PointerButton::Left,
            pos,
            ..
        }) = event
        else {
            return;
        };
        if !(ctx.state.pressed && ctx.hover_self) {
            return;
        }
        let theme = ctx
            .environment
            .get::<sequoia_style::Theme>()
            .unwrap_or_else(sequoia_style::Theme::dark);
        let size = self.size(&theme);
        let widths = self.widths(|label| ctx.text_width(label, size));
        let sep = ctx.text_width(&self.separator, size);
        let offsets = crumb_offsets(&widths, sep, GAP);
        if let Some(index) = crumb_at(pos.x, ctx.rect.left(), &offsets, &widths)
            && let Some(f) = self.items.get(index).and_then(|c| c.on_click.clone())
        {
            f();
            ctx.handled();
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        let path: Vec<&str> = self.items.iter().map(|c| c.label.as_str()).collect();
        Some(Accessible::new(AccessibleRole::Group, path.join(" / ")))
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let size = self.size(&theme);
        let widths = self.widths(|label| ctx.text_width(label, size));
        let sep = ctx.text_width(&self.separator, size);
        let offsets = crumb_offsets(&widths, sep, GAP);
        let baseline = ctx.rect.top() + ctx.rect.size.height * 0.5 + size * 0.35;
        let left = ctx.rect.left();
        let last = self.items.len().saturating_sub(1);
        for (index, crumb) in self.items.iter().enumerate() {
            let x = left + offsets[index];
            let color = if index == last {
                theme.text
            } else if crumb.clickable() {
                theme.accent
            } else {
                theme.text_secondary
            };
            ctx.draw_text(&crumb.label, (x, baseline), size, color);
            if index < last {
                let sx = x + widths[index] + GAP;
                ctx.draw_text(&self.separator, (sx, baseline), size, theme.disabled);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_skip_separators() {
        let offsets = crumb_offsets(&[10.0, 20.0, 5.0], 4.0, 2.0);
        assert_eq!(offsets, vec![0.0, 18.0, 46.0]);
    }

    #[test]
    fn crumb_at_maps_positions_to_items() {
        let widths = [10.0, 20.0];
        let offsets = crumb_offsets(&widths, 4.0, 2.0);
        assert_eq!(crumb_at(5.0, 0.0, &offsets, &widths), Some(0));
        assert_eq!(
            crumb_at(17.0, 0.0, &offsets, &widths),
            None,
            "separator gap"
        );
        assert_eq!(crumb_at(22.0, 0.0, &offsets, &widths), Some(1));
        assert_eq!(crumb_at(100.0, 0.0, &offsets, &widths), None);
    }
}
