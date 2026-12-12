#![forbid(unsafe_code)]

use std::rc::Rc;

use sequoia_core::{BlendMode, Color, Dirty, Fill, Length, Point, Rect, Size, TexInput, Vec2};
use sequoia_input::{
    CursorIcon, Event, EventPhase, ImeEvent, Key, KeyEvent, Modifiers, PointerButton, PointerEvent,
};
use sequoia_layout::LayoutStyle;

use crate::live::Live;
use crate::painter::Painter;
use crate::shader_pass::{ShaderChain, ShaderPass};
use crate::view::{EventCtx, PaintCtx, View};

#[derive(Clone)]
pub struct KeyBinding {
    pub key: Key,

    pub modifiers: Modifiers,
    action: Rc<dyn Fn()>,
}

impl KeyBinding {
    pub fn new(key: Key, modifiers: Modifiers, action: impl Fn() + 'static) -> Self {
        Self {
            key,
            modifiers,
            action: Rc::new(action),
        }
    }

    pub fn fire(&self) {
        (self.action)();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub pos: Vec2,
    pub zoom: f32,
}

impl Camera {
    pub fn new(pos: Vec2, zoom: f32) -> Self {
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        Self { pos, zoom }
    }

    pub fn identity() -> Self {
        Self {
            pos: Vec2::ZERO,
            zoom: 1.0,
        }
    }
}

#[derive(Clone)]
pub struct Canvas {
    background: Option<Fill>,
    focusable: bool,
    capturable: bool,
    cursor: CursorIcon,
    cursor_live: Option<Live<CursorIcon>>,
    accessibility_label: Option<String>,
    style: LayoutStyle,
    draw: Rc<dyn Fn(&mut Painter)>,
    on_pointer: Option<Rc<dyn Fn(Point, &PointerEvent, &mut EventCtx)>>,
    bindings: Vec<KeyBinding>,
    on_key: Option<Rc<dyn Fn(&KeyEvent) -> bool>>,
    on_key_up: Option<Rc<dyn Fn(&KeyEvent) -> bool>>,
    on_ime: Option<Rc<dyn Fn(&ImeEvent) -> bool>>,
    text_input: Option<Rc<dyn Fn() -> bool>>,
    track: Option<Rc<dyn Fn()>>,
    clip: bool,

    overflow: f32,

    grid: Option<(f32, Color)>,

    axes: Option<Color>,

    snap: Option<f32>,

    camera: Option<Camera>,
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl Canvas {
    pub fn new() -> Self {
        Self {
            background: None,
            focusable: true,
            capturable: true,
            cursor: CursorIcon::Default,
            cursor_live: None,
            accessibility_label: None,
            style: LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fill(1.0),
                ..LayoutStyle::default()
            },
            draw: Rc::new(|_| {}),
            on_pointer: None,
            bindings: Vec::new(),
            on_key: None,
            on_key_up: None,
            on_ime: None,
            text_input: None,
            track: None,
            clip: true,
            overflow: 0.0,
            grid: None,
            axes: None,
            snap: None,
            camera: None,
        }
    }

    pub fn background(mut self, fill: impl Into<Fill>) -> Self {
        self.background = Some(fill.into());
        self
    }

    pub fn no_background(mut self) -> Self {
        self.background = None;
        self
    }

    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    pub fn capture(mut self, capturable: bool) -> Self {
        self.capturable = capturable;
        self
    }

    pub fn cursor(mut self, cursor: CursorIcon) -> Self {
        self.cursor = cursor;
        self
    }

    /// Cursor driven by a live value (e.g. a `Signal<CursorIcon>` the
    /// pointer handler updates from hit testing), overriding `cursor`.
    pub fn cursor_live(mut self, cursor: impl Into<Live<CursorIcon>>) -> Self {
        self.cursor_live = Some(cursor.into());
        self
    }

    /// Label exposed to assistive technology (role `Group`). Without
    /// it the canvas has no accessible node.
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    fn effective_cursor(&self) -> CursorIcon {
        match &self.cursor_live {
            Some(live) => live.target_untracked(),
            None => self.cursor,
        }
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.style = self.style.width(width.into());
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.style = self.style.height(height.into());
        self
    }

    pub fn min_width(mut self, v: f32) -> Self {
        self.style = self.style.min_width(v);
        self
    }

    pub fn max_width(mut self, v: f32) -> Self {
        self.style = self.style.max_width(v);
        self
    }

    pub fn min_height(mut self, v: f32) -> Self {
        self.style = self.style.min_height(v);
        self
    }

    pub fn max_height(mut self, v: f32) -> Self {
        self.style = self.style.max_height(v);
        self
    }

    pub fn flex(mut self, weight: f32) -> Self {
        self.style = self.style.flex(weight);
        self
    }

    pub fn expand(self) -> Self {
        self.flex(1.0)
    }

    pub fn fill_width(mut self) -> Self {
        self.style = self.style.width(Length::Fill(1.0));
        self
    }

    pub fn fill_height(mut self) -> Self {
        self.style = self.style.height(Length::Fill(1.0));
        self
    }

    pub fn fill_size(self) -> Self {
        self.fill_width().fill_height()
    }

    pub fn on_draw(mut self, draw: impl Fn(&mut Painter) + 'static) -> Self {
        self.draw = Rc::new(draw);
        self
    }

    /// Replaces the canvas draw with `content` piped through `shader`.
    ///
    /// `content` renders into an offscreen target and `shader` is drawn over the
    /// whole canvas with that target bound as its `content` input. The shader
    /// must be registered (see `App::shader_type`).
    #[must_use]
    pub fn with_effect<E>(mut self, shader: E, content: impl Fn(&mut Painter) + 'static) -> Self
    where
        E: sequoia_shader::SequoiShader + Copy + 'static,
    {
        self.draw = Rc::new(move |g: &mut Painter| {
            let rect = g.rect();
            let (target, ()) = g.group(rect.size, sequoia_core::BlendMode::Normal, |inner| {
                content(inner)
            });
            g.shader(
                shader,
                rect,
                &[("content", sequoia_core::TexInput::Target(target))],
            );
        });
        self
    }

    /// Replaces the canvas draw with a configured shader pass.
    ///
    /// The pass draws over the canvas bounds unless [`ShaderPass::at`] was
    /// used. Missing registrations log a warning and skip the draw.
    #[must_use]
    pub fn with_shader_pass<S>(mut self, pass: ShaderPass<S>) -> Self
    where
        S: sequoia_shader::SequoiShader + Copy + 'static,
    {
        self.draw = Rc::new(move |g: &mut Painter| {
            pass.draw(g);
        });
        self
    }

    /// Replaces the canvas draw with `content` piped through a configured pass.
    ///
    /// The pass's first declared texture is bound to the captured content unless
    /// the pass already binds it explicitly. Use this instead of `with_effect`
    /// when the effect has extra uniforms, a blend mode, or a UV window.
    #[must_use]
    pub fn with_effect_pass<S>(
        mut self,
        pass: ShaderPass<S>,
        content: impl Fn(&mut Painter) + 'static,
    ) -> Self
    where
        S: sequoia_shader::SequoiShader + Copy + 'static,
    {
        self.draw = Rc::new(move |g: &mut Painter| {
            let rect = g.rect();
            let (target, ()) = g.group(rect.size, BlendMode::Normal, |inner| content(inner));
            pass.clone()
                .at(rect)
                .primary_input(TexInput::Target(target))
                .draw(g);
        });
        self
    }

    /// Captures two layers and feeds them to the pass in declaration order.
    ///
    /// This is the convenient form of a transition or a two-input composite:
    /// the first shader texture receives `first`, the second receives `second`.
    #[must_use]
    pub fn with_layer_effect<S>(
        mut self,
        pass: ShaderPass<S>,
        first: impl Fn(&mut Painter) + 'static,
        second: impl Fn(&mut Painter) + 'static,
    ) -> Self
    where
        S: sequoia_shader::SequoiShader + Copy + 'static,
    {
        self.draw = Rc::new(move |g: &mut Painter| {
            let rect = g.rect();
            let (first_target, ()) = g.group(rect.size, BlendMode::Normal, |inner| first(inner));
            let (second_target, ()) = g.group(rect.size, BlendMode::Normal, |inner| second(inner));
            pass.clone()
                .at(rect)
                .layers(
                    TexInput::Target(first_target),
                    TexInput::Target(second_target),
                )
                .draw(g);
        });
        self
    }

    /// Pipes `content` through every pass in `chain`.
    ///
    /// Intermediate results live in offscreen targets; the final pass draws
    /// into the canvas. A pass that is not registered is skipped and its input
    /// is forwarded, so an optional effect does not blank the layer.
    #[must_use]
    pub fn with_effect_chain(
        mut self,
        content: impl Fn(&mut Painter) + 'static,
        chain: ShaderChain,
    ) -> Self {
        self.draw = Rc::new(move |g: &mut Painter| {
            if chain.is_empty() {
                content(g);
                return;
            }
            let rect = g.rect();
            let (mut target, ()) = g.group(rect.size, BlendMode::Normal, |inner| content(inner));
            let count = chain.len();
            for (index, pass) in chain.passes().iter().enumerate() {
                if index + 1 == count {
                    if !(pass)(g, rect, TexInput::Target(target)) {
                        g.blit(target, rect, [0.0, 0.0, 1.0, 1.0]);
                    }
                } else {
                    let (next, drawn) = g.group(rect.size, BlendMode::Normal, |inner| {
                        (pass)(inner, rect, TexInput::Target(target))
                    });
                    if drawn {
                        target = next;
                    }
                }
            }
        });
        self
    }

    /// Replaces the canvas draw with `content` masked by `mask`.
    ///
    /// Both closures render into their own offscreen target; the built-in
    /// `apply_mask` shader keeps the layer color and multiplies its alpha by the
    /// mask alpha.
    #[must_use]
    pub fn with_mask(
        mut self,
        mask: impl Fn(&mut Painter) + 'static,
        content: impl Fn(&mut Painter) + 'static,
    ) -> Self {
        self.draw = Rc::new(move |g: &mut Painter| {
            let rect = g.rect();
            let (mask_target, ()) = g.group(rect.size, sequoia_core::BlendMode::Normal, |inner| {
                mask(inner)
            });
            let (layer_target, ()) = g.group(rect.size, sequoia_core::BlendMode::Normal, |inner| {
                content(inner)
            });
            g.shader(
                sequoia_shader::ApplyMask,
                rect,
                &[
                    ("mask", sequoia_core::TexInput::Target(mask_target)),
                    ("layer", sequoia_core::TexInput::Target(layer_target)),
                ],
            );
        });
        self
    }

    pub fn on_pointer(
        mut self,
        handler: impl Fn(Point, &PointerEvent, &mut EventCtx) + 'static,
    ) -> Self {
        self.on_pointer = Some(Rc::new(handler));
        self
    }

    pub fn key(mut self, key: Key, modifiers: Modifiers, action: impl Fn() + 'static) -> Self {
        self.bindings.push(KeyBinding::new(key, modifiers, action));
        self
    }

    pub fn on_key(mut self, handler: impl Fn(&KeyEvent) -> bool + 'static) -> Self {
        self.on_key = Some(Rc::new(handler));
        self
    }

    /// Forwards key releases to `handler`, which returns `true` when the event
    /// was consumed. Use it together with [`Canvas::on_key`] to hold something
    /// for exactly as long as the key is down.
    pub fn on_key_up(mut self, handler: impl Fn(&KeyEvent) -> bool + 'static) -> Self {
        self.on_key_up = Some(Rc::new(handler));
        self
    }

    /// Forwards platform input-method events to `handler`.
    ///
    /// Return `true` from the handler when the event was consumed. Composition
    /// events only reach the canvas while [`Canvas::text_input`] reports that it
    /// is editing text.
    pub fn on_ime(mut self, handler: impl Fn(&ImeEvent) -> bool + 'static) -> Self {
        self.on_ime = Some(Rc::new(handler));
        self
    }

    /// Reports this canvas as a text input while `editing` returns `true`.
    ///
    /// Hosts use this to keep plain-key accelerators from stealing keystrokes
    /// and to enable the platform IME while an inline text editor is open on the
    /// canvas. The predicate is read on every keystroke, so it can follow a
    /// signal instead of the view being rebuilt.
    pub fn text_input(mut self, editing: impl Fn() -> bool + 'static) -> Self {
        self.text_input = Some(Rc::new(editing));
        self
    }

    pub fn track(mut self, track: impl Fn() + 'static) -> Self {
        self.track = Some(Rc::new(track));
        self
    }

    pub fn clip(mut self, clip: bool) -> Self {
        self.clip = clip;
        self
    }

    pub fn allow_overflow(mut self, px: f32) -> Self {
        self.overflow = if px.is_finite() { px.max(0.0) } else { 0.0 };
        self
    }

    pub fn overflow_px(self, px: f32) -> Self {
        self.allow_overflow(px)
    }

    pub fn paint_overflow(&self) -> f32 {
        self.overflow
    }

    pub fn grid(mut self, step: f32) -> Self {
        self.grid = Some((step, Color::rgba(0.5, 0.5, 0.5, 0.08)));
        self
    }

    pub fn grid_colored(mut self, step: f32, color: Color) -> Self {
        self.grid = Some((step, color));
        self
    }

    pub fn axes(mut self) -> Self {
        self.axes = Some(Color::rgba(0.5, 0.5, 0.5, 0.25));
        self
    }

    pub fn axes_colored(mut self, color: Color) -> Self {
        self.axes = Some(color);
        self
    }

    pub fn snap_every(mut self, step: f32) -> Self {
        self.snap = Some(step);
        self
    }

    pub fn snap_step(&self) -> Option<f32> {
        self.snap
    }

    pub fn snap_value(&self, value: f32) -> f32 {
        match self.snap {
            Some(step) => Self::snap(value, step),
            None => value,
        }
    }

    pub fn camera(mut self, pos: Vec2, zoom: f32) -> Self {
        self.camera = Some(Camera::new(pos, zoom));
        self
    }

    pub fn no_camera(mut self) -> Self {
        self.camera = None;
        self
    }

    pub fn camera_value(&self) -> Option<Camera> {
        self.camera
    }

    pub fn background_fill(&self) -> Option<&Fill> {
        self.background.as_ref()
    }

    pub fn is_focusable(&self) -> bool {
        self.focusable
    }

    pub fn cursor_icon_value(&self) -> CursorIcon {
        self.effective_cursor()
    }

    pub fn binding_count(&self) -> usize {
        self.bindings.len()
    }

    pub fn world_to_local(world: Point, cam: Vec2, zoom: f32) -> Point {
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        Point::new((world.x - cam.x) * zoom, (world.y - cam.y) * zoom)
    }

    pub fn local_to_world(local: Point, cam: Vec2, zoom: f32) -> Point {
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        Point::new(cam.x + local.x / zoom, cam.y + local.y / zoom)
    }

    pub fn view_bounds(size: Size, cam: Vec2, zoom: f32) -> Rect {
        let zoom = if zoom.is_finite() && zoom > 0.0 {
            zoom
        } else {
            1.0
        };
        Rect::from_xywh(cam.x, cam.y, size.width / zoom, size.height / zoom)
    }

    pub fn fit_view(content: Rect, size: Size, padding: f32) -> (Vec2, f32) {
        // A NaN camera position would poison every world/local conversion in
        // the canvas, so invalid input falls back to the identity view.
        let finite_content = content.left().is_finite()
            && content.top().is_finite()
            && content.size.width.is_finite()
            && content.size.height.is_finite();
        if !finite_content || !size.width.is_finite() || !size.height.is_finite() {
            return (Vec2::new(0.0, 0.0), 1.0);
        }
        if size.width <= 0.0 || size.height <= 0.0 {
            return (Vec2::new(content.left(), content.top()), 1.0);
        }
        let pad = if padding.is_finite() {
            padding.max(0.0)
        } else {
            0.0
        };
        let cw = (content.size.width + pad * 2.0).max(1.0);
        let ch = (content.size.height + pad * 2.0).max(1.0);
        let zoom = (size.width / cw).min(size.height / ch).clamp(0.01, 100.0);
        let cx = content.left() + content.size.width * 0.5;
        let cy = content.top() + content.size.height * 0.5;
        let cam = Vec2::new(
            cx - size.width / (2.0 * zoom),
            cy - size.height / (2.0 * zoom),
        );
        (cam, zoom)
    }

    pub fn snap(value: f32, step: f32) -> f32 {
        // An infinite step is not a grid: `value / inf` is 0 and `0 * inf` is
        // NaN, which then leaks into the camera.
        if !step.is_finite() || !(step > 0.0) || !value.is_finite() {
            return value;
        }
        (value / step).round() * step
    }

    pub fn snap_point(p: Point, step: f32) -> Point {
        Point::new(Self::snap(p.x, step), Self::snap(p.y, step))
    }

    pub fn lod_banded(zoom: f32, breaks: &[f32]) -> usize {
        if !(zoom > 0.0) {
            return breaks.len();
        }
        for (i, b) in breaks.iter().enumerate() {
            if zoom >= *b {
                return i;
            }
        }
        breaks.len()
    }

    pub fn show_detail(zoom: f32, world: f32, min_px: f32) -> bool {
        if !(zoom > 0.0) || !(world > 0.0) || !(min_px > 0.0) {
            return false;
        }
        world * zoom >= min_px
    }

    pub fn detail_alpha(zoom: f32, world: f32, min_px: f32, fade_px: f32) -> f32 {
        if !(zoom > 0.0) || !(world > 0.0) || !(min_px > 0.0) {
            return 0.0;
        }
        let px = world * zoom;
        if px <= min_px {
            return 0.0;
        }
        if !(fade_px > 0.0) {
            return 1.0;
        }
        ((px - min_px) / fade_px).clamp(0.0, 1.0)
    }
}

impl View for Canvas {
    fn body(&self) -> impl View + 'static {
        if let Some(track) = &self.track {
            track();
        }
        crate::views::Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        self.focusable
    }

    fn captures_pointer(&self) -> bool {
        self.capturable
    }

    fn has_visual_state(&self) -> bool {
        true
    }

    fn accepts_text_input(&self) -> bool {
        self.text_input.as_ref().is_some_and(|editing| editing())
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> sequoia_input::CursorIcon {
        self.effective_cursor()
    }

    fn accessibility(&self) -> Option<crate::a11y::Accessible> {
        self.accessibility_label.as_ref().map(|label| {
            crate::a11y::Accessible::new(crate::a11y::AccessibleRole::Group, label.clone())
        })
    }

    fn layout_style(&self) -> LayoutStyle {
        self.style
    }

    fn signal_dirty(&self) -> Dirty {
        Dirty::CANVAS
    }

    fn clip_self(&self) -> bool {
        self.clip && self.overflow <= 0.0
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if ctx.phase != EventPhase::Target {
            return;
        }
        match event {
            Event::Pointer(ev) => {
                if self.focusable
                    && let PointerEvent::Down {
                        button: PointerButton::Left,
                        ..
                    } = ev
                {
                    ctx.request_focus();
                }
                if let Some(handler) = &self.on_pointer {
                    let screen = match *ev {
                        PointerEvent::Down { pos, .. }
                        | PointerEvent::Move { pos, .. }
                        | PointerEvent::Up { pos, .. }
                        | PointerEvent::Wheel { pos, .. }
                        | PointerEvent::PenMove { pos, .. }
                        | PointerEvent::PenDown { pos, .. }
                        | PointerEvent::PenUp { pos, .. }
                        | PointerEvent::TouchDown { pos, .. }
                        | PointerEvent::TouchMove { pos, .. }
                        | PointerEvent::TouchUp { pos, .. }
                        | PointerEvent::Pinch { pos, .. } => pos,

                        _ => ctx.pos,
                    };

                    let mut local =
                        Point::new(screen.x - ctx.rect.left(), screen.y - ctx.rect.top());
                    if let Some(step) = self.snap {
                        local = Self::snap_point(local, step);
                    }
                    handler(local, ev, ctx);
                }
            }
            Event::Key(key) => {
                for b in &self.bindings {
                    if b.key == key.key && b.modifiers == key.modifiers {
                        b.fire();
                        ctx.handled();
                        return;
                    }
                }
                if let Some(handler) = &self.on_key
                    && handler(key)
                {
                    ctx.handled();
                }
            }
            Event::KeyUp(key) => {
                if let Some(handler) = &self.on_key_up
                    && handler(key)
                {
                    ctx.handled();
                }
            }
            Event::Ime(ime) => {
                if let Some(handler) = &self.on_ime
                    && handler(ime)
                {
                    ctx.handled();
                }
            }
            Event::FilesHovered { .. } | Event::FilesDropped { .. } | Event::FilesCancelled => {}

            _ => {}
        }
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        if self.clip && self.overflow > 0.0 && !ctx.rect.is_empty() {
            ctx.push_clip(ctx.rect.inflate(self.overflow, self.overflow));
        }
        let mut g = Painter::new(ctx);
        if let Some(bg) = &self.background {
            let rect = g.rect();
            g.fill(rect, bg.clone());
        }

        if let Some((step, color)) = self.grid {
            match self.camera {
                Some(cam) => {
                    let s = step * cam.zoom;
                    let off = Vec2::new(-cam.pos.x * cam.zoom, -cam.pos.y * cam.zoom);
                    g.grid_offset(s, off, color);
                }
                None => {
                    g.grid(step, color);
                }
            }
        }
        if let Some(color) = self.axes {
            let origin = match self.camera {
                Some(cam) => Self::world_to_local(Point::ZERO, cam.pos, cam.zoom),
                None => Point::new(g.size().width * 0.5, g.size().height * 0.5),
            };
            g.axes(origin, color, 1.0);
        }
        (self.draw)(&mut g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_xywh(x, y, w, h)
    }

    #[test]
    fn fill_helpers_override_canvas_size() {
        let c = Canvas::new()
            .width(10.0)
            .height(20.0)
            .fill_width()
            .fill_height();
        let style = c.layout_style();
        assert_eq!(style.width, Length::Fill(1.0));
        assert_eq!(style.height, Length::Fill(1.0));
    }

    #[test]
    fn overflow_disables_exact_clip() {
        use crate::view::View;
        assert_eq!(Canvas::new().paint_overflow(), 0.0);
        assert!(Canvas::new().clip_self());
        let c = Canvas::new().allow_overflow(7.0);
        assert!((c.paint_overflow() - 7.0).abs() < 1e-6);
        assert!(!c.clip_self(), "z overflow clip idzie w paint_self");
        assert!(Canvas::new().allow_overflow(f32::NAN).clip_self());
        assert!(Canvas::new().allow_overflow(-5.0).clip_self());
        assert!(!Canvas::new().clip(false).clip_self());
    }

    #[test]
    fn camera_roundtrip_local() {
        let cam = Vec2::new(100.0, 200.0);
        let world = Point::new(150.0, 260.0);
        let local = Canvas::world_to_local(world, cam, 2.0);
        assert_eq!(local, Point::new(100.0, 120.0));
        assert_eq!(Canvas::local_to_world(local, cam, 2.0), world);
        assert_eq!(
            Canvas::local_to_world(local, cam, 0.0),
            Point::new(cam.x + local.x, cam.y + local.y)
        );
    }

    #[test]
    fn view_bounds_matches_camera() {
        let size = Size::new(200.0, 100.0);
        let cam = Vec2::new(0.0, 0.0);
        let world = Canvas::view_bounds(size, cam, 2.0);
        assert_eq!(world.size, Size::new(100.0, 50.0));
        assert!((world.left() - cam.x).abs() < 1e-4);
        assert!((world.top() - cam.y).abs() < 1e-4);
        let flat = Canvas::view_bounds(size, cam, 0.0);
        assert!((flat.size.width - 200.0).abs() < 1e-4);
    }

    #[test]
    fn fit_view_centers_content() {
        let content = vp(0.0, 0.0, 400.0, 200.0);
        let size = Size::new(800.0, 600.0);
        let (cam, zoom) = Canvas::fit_view(content, size, 0.0);
        assert_eq!(zoom, 2.0);
        let center = Canvas::world_to_local(Point::new(200.0, 100.0), cam, zoom);
        assert_eq!(center, Point::new(400.0, 300.0));
        assert_eq!(
            Canvas::fit_view(content, Size::ZERO, 0.0),
            (Vec2::new(0.0, 0.0), 1.0)
        );
    }

    #[test]
    fn snap_and_fit_view_reject_non_finite_input() {
        assert_eq!(Canvas::snap(13.0, f32::INFINITY), 13.0);
        assert_eq!(Canvas::snap(13.0, f32::NAN), 13.0);
        assert!(
            Canvas::snap(f32::NAN, 10.0).is_nan(),
            "non-finite value passes through"
        );

        let nan_rect = vp(f32::NAN, 0.0, 400.0, 200.0);
        let (cam, zoom) = Canvas::fit_view(nan_rect, Size::new(800.0, 600.0), 0.0);
        assert!(cam.x.is_finite() && cam.y.is_finite());
        assert!(zoom.is_finite() && zoom > 0.0);

        let (cam, _) = Canvas::fit_view(
            vp(0.0, 0.0, 400.0, 200.0),
            Size::new(f32::INFINITY, 600.0),
            0.0,
        );
        assert!(cam.x.is_finite() && cam.y.is_finite());
    }

    #[test]
    fn snap_rounds_to_grid() {
        assert_eq!(Canvas::snap(13.0, 10.0), 10.0);
        assert_eq!(Canvas::snap(17.0, 10.0), 20.0);
        assert_eq!(Canvas::snap(-3.0, 10.0), 0.0);
        assert_eq!(Canvas::snap(13.0, 0.0), 13.0);
        assert_eq!(Canvas::snap(13.0, -5.0), 13.0);
        let p = Canvas::snap_point(Point::new(13.0, 27.0), 10.0);
        assert_eq!(p, Point::new(10.0, 30.0));
    }

    #[test]
    fn lod_bands_from_full_to_coarse() {
        let breaks = [1.0, 0.55, 0.3];
        assert_eq!(Canvas::lod_banded(2.0, &breaks), 0);
        assert_eq!(Canvas::lod_banded(1.0, &breaks), 0);
        assert_eq!(Canvas::lod_banded(0.7, &breaks), 1);
        assert_eq!(Canvas::lod_banded(0.55, &breaks), 1);
        assert_eq!(Canvas::lod_banded(0.4, &breaks), 2);
        assert_eq!(Canvas::lod_banded(0.1, &breaks), 3);
        assert_eq!(Canvas::lod_banded(0.1, &[]), 0);
        assert_eq!(Canvas::lod_banded(0.0, &breaks), 3);
        assert_eq!(Canvas::lod_banded(-1.0, &breaks), 3);
        assert_eq!(Canvas::lod_banded(f32::NAN, &breaks), 3);
    }

    #[test]
    fn show_detail_hides_subpixel_stuff() {
        assert!(Canvas::show_detail(1.0, 100.0, 6.0));
        assert!(Canvas::show_detail(0.06, 100.0, 6.0));
        assert!(!Canvas::show_detail(0.05, 100.0, 6.0));
        assert!(!Canvas::show_detail(1.0, 100.0, 0.0));
        assert!(!Canvas::show_detail(0.0, 100.0, 6.0));
        assert!(!Canvas::show_detail(f32::NAN, 100.0, 6.0));
    }

    #[test]
    fn detail_alpha_ramps_without_popping() {
        assert_eq!(Canvas::detail_alpha(0.05, 100.0, 6.0, 4.0), 0.0);
        assert_eq!(Canvas::detail_alpha(0.08, 100.0, 6.0, 4.0), 0.5);
        assert_eq!(Canvas::detail_alpha(1.0, 100.0, 6.0, 4.0), 1.0);
        assert_eq!(Canvas::detail_alpha(1.0, 100.0, 6.0, 0.0), 1.0);
        assert_eq!(Canvas::detail_alpha(0.0, 100.0, 6.0, 4.0), 0.0);
    }

    #[test]
    fn default_cursor_is_default() {
        assert_eq!(
            Canvas::new().cursor_icon_value(),
            sequoia_input::CursorIcon::Default
        );
        assert_eq!(
            Canvas::new()
                .cursor(sequoia_input::CursorIcon::Crosshair)
                .cursor_icon_value(),
            sequoia_input::CursorIcon::Crosshair
        );
    }

    #[test]
    fn cursor_live_overrides_static_cursor() {
        let cursor = sequoia_reactive::Signal::new(sequoia_input::CursorIcon::Grab);
        let canvas = Canvas::new()
            .cursor(sequoia_input::CursorIcon::Crosshair)
            .cursor_live(crate::live::Live::of_signal(cursor.clone()));
        assert_eq!(canvas.cursor_icon_value(), sequoia_input::CursorIcon::Grab);
        cursor.set(sequoia_input::CursorIcon::Grabbing);
        assert_eq!(
            canvas.cursor_icon_value(),
            sequoia_input::CursorIcon::Grabbing
        );
    }

    #[test]
    fn accessibility_label_exposes_group_node() {
        let canvas = Canvas::new().accessibility_label("Drawing canvas");
        let node = canvas.accessibility().expect("accessible node");
        assert_eq!(node.role, crate::a11y::AccessibleRole::Group);
        assert_eq!(node.label, "Drawing canvas");
        assert!(Canvas::new().accessibility().is_none());
    }
}
