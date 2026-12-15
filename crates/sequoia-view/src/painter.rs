#![forbid(unsafe_code)]

use std::rc::Rc;

use sequoia_core::{
    BrushStroke, Color, Fill, GradientKind, GradientStops, ImageSampling, ImageSource, Pixels,
    Point, Rect, Shadow, Size, SpanMask, StrokeSpace, TargetFormat, Transform, Vec2,
};
use sequoia_text::{FontStyle, FontWeight, LineHeight, ShapedText, WrapMode};

use crate::paint_draw::crisp_axis_line;
use crate::view::PaintCtx;

pub struct Painter<'a, 'b> {
    ctx: &'a mut PaintCtx<'b>,
    origin: Point,
    size: Size,

    transform: Transform,

    current_blend: sequoia_core::BlendMode,
}

impl<'a, 'b> Painter<'a, 'b> {
    pub fn new(ctx: &'a mut PaintCtx<'b>) -> Self {
        debug_assert!(
            ctx.draw_offset.x == 0.0 && ctx.draw_offset.y == 0.0,
            "Painter not using draw_offset - remove translate/set_draw_offset"
        );
        let origin = ctx.rect.origin;
        let size = ctx.rect.size;
        Self {
            ctx,
            origin,
            size,
            transform: Transform::IDENTITY,
            current_blend: sequoia_core::BlendMode::Normal,
        }
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn rect(&self) -> Rect {
        Rect::new(Point::ZERO, self.size)
    }

    pub fn origin_global(&self) -> Point {
        self.origin
    }

    pub fn ctx(&mut self) -> &mut PaintCtx<'b> {
        self.ctx
    }

    pub fn push_list_transform(&mut self, t: Transform) {
        self.ctx.list.push_transform(t);
    }

    pub fn pop_list_transform(&mut self) {
        self.ctx.list.pop_transform();
    }

    pub fn with_transform<R>(&mut self, t: Transform, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = self.transform;
        self.transform = t.then(prev);
        let r = f(self);
        self.transform = prev;
        r
    }

    pub fn unproject(&self, p: Point) -> Option<Point> {
        let inv = self.transform.inverse()?;
        Some(inv.apply(Point::new(p.x - self.origin.x, p.y - self.origin.y)))
    }

    fn unit_scale(&self) -> f32 {
        self.transform.apply_vec(Vec2::new(1.0, 0.0)).length()
    }

    fn stroke_scale(&self, stroke: BrushStroke) -> f32 {
        match stroke.space {
            StrokeSpace::Local => self.unit_scale(),
            StrokeSpace::Screen => 1.0,
            _ => self.unit_scale(),
        }
    }

    fn stroke_style(&self, stroke: BrushStroke) -> sequoia_draw::StrokeStyle {
        use sequoia_draw::StrokeStyle;
        let w = (stroke.width * self.stroke_scale(stroke)).max(0.0);
        if stroke.rounded {
            StrokeStyle::round(w)
        } else {
            StrokeStyle::new(w)
        }
    }

    pub fn to_global_rect(&self, r: Rect) -> Rect {
        if r.is_empty() {
            return r;
        }
        let r = self.transform.apply_rect_aabb(r);
        Rect::from_xywh(
            r.left() + self.origin.x,
            r.top() + self.origin.y,
            r.size.width,
            r.size.height,
        )
    }

    pub fn to_global_point(&self, p: Point) -> Point {
        let p = self.transform.apply(p);
        Point::new(p.x + self.origin.x, p.y + self.origin.y)
    }

    pub fn to_local_point(&self, p: Point) -> Point {
        Point::new(p.x - self.origin.x, p.y - self.origin.y)
    }

    pub fn fill(&mut self, rect: Rect, fill: Fill) -> Rect {
        self.rounded(rect, 0.0, fill)
    }

    pub fn rounded(&mut self, rect: Rect, radius: f32, fill: Fill) -> Rect {
        if rect.is_empty() || !fill.is_visible() {
            return Rect::ZERO;
        }
        let global = self.to_global_rect(rect);

        let radius = radius * self.unit_scale();
        let radius = if radius.is_finite() {
            radius
                .clamp(0.0, global.size.width.min(global.size.height) * 0.5)
                .max(0.0)
        } else {
            0.0
        };
        match fill {
            Fill::Solid(color) => {
                if color.a <= 0.0 {
                    return Rect::ZERO;
                }
                self.ctx.list.push_quad(global, color, radius);
                rect
            }
            Fill::Gradient { kind, stops } => self.push_gradient(rect, radius, kind, stops),
        }
    }

    pub fn circle(&mut self, center: Point, radius: f32, fill: Fill) -> Rect {
        if !(radius > 0.0) || !radius.is_finite() || !fill.is_visible() {
            return Rect::ZERO;
        }
        let rect = Rect::from_xywh(
            center.x - radius,
            center.y - radius,
            radius * 2.0,
            radius * 2.0,
        );

        let gr = radius * self.unit_scale();
        if !(gr > 0.0) {
            return Rect::ZERO;
        }
        match fill {
            Fill::Solid(color) => {
                if color.a <= 0.0 {
                    return Rect::ZERO;
                }
                let global = self.to_global_rect(rect);
                self.ctx.list.push_quad(global, color, gr);
                rect
            }
            Fill::Gradient { kind, stops } => {
                let kind = match kind {
                    GradientKind::Radial { radius: r } if r <= 0.0 => {
                        GradientKind::Radial { radius: gr }
                    }
                    other => other,
                };
                self.push_gradient(rect, gr, kind, stops)
            }
        }
    }

    pub fn ring(&mut self, center: Point, radius: f32, width: f32, color: Color) -> Rect {
        if !(radius > 0.0) || !(width > 0.0) || !width.is_finite() || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let k = self.unit_scale();
        let mut path = sequoia_draw::Path::new();
        path.circle(self.to_global_point(center), radius * k);
        let bounds = self
            .ctx
            .stroke(&path, &self.stroke_style(BrushStroke::new(width)), color);
        self.to_local_bounds(bounds)
    }

    pub fn line(&mut self, from: Point, to: Point, stroke: BrushStroke, color: Color) -> Rect {
        if !stroke.is_visible() || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let style = self.stroke_style(stroke);
        let from = self.to_global_point(from);
        let to = self.to_global_point(to);
        let (from, to) = crisp_axis_line(
            from,
            to,
            stroke.width * self.stroke_scale(stroke),
            self.ctx.scale_factor(),
        );
        let mut path = sequoia_draw::Path::new();
        path.move_to(from).line_to(to);
        let bounds = self.ctx.stroke(&path, &style, color);
        self.to_local_bounds(bounds)
    }

    pub fn polyline(&mut self, points: &[Point], stroke: BrushStroke, color: Color) -> Rect {
        if points.len() < 2 || !stroke.is_visible() || color.a <= 0.0 {
            return Rect::ZERO;
        }
        use sequoia_draw::Path;
        let style = self.stroke_style(stroke);
        let mut path = Path::new();
        let mut it = points.iter();

        path.move_to(self.to_global_point(*it.next().unwrap_or(&Point::ZERO)));
        for p in it {
            path.line_to(self.to_global_point(*p));
        }
        let bounds = self.ctx.stroke(&path, &style, color);
        self.to_local_bounds(bounds)
    }

    pub fn curve(
        &mut self,
        p0: Point,
        c0: Point,
        c1: Point,
        p1: Point,
        stroke: BrushStroke,
        color: Color,
    ) -> Rect {
        let span = (p1.x - p0.x).abs() + (p1.y - p0.y).abs();
        let n = ((span / 12.0) as usize).clamp(4, 32);
        let mut pts = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            pts.push(Point::new(
                u * u * u * p0.x
                    + 3.0 * u * u * t * c0.x
                    + 3.0 * u * t * t * c1.x
                    + t * t * t * p1.x,
                u * u * u * p0.y
                    + 3.0 * u * u * t * c0.y
                    + 3.0 * u * t * t * c1.y
                    + t * t * t * p1.y,
            ));
        }
        self.polyline(&pts, stroke, color)
    }

    pub fn rect_outline(
        &mut self,
        rect: Rect,
        radius: f32,
        stroke: BrushStroke,
        color: Color,
    ) -> Rect {
        if rect.is_empty() || !stroke.is_visible() || color.a <= 0.0 {
            return Rect::ZERO;
        }
        use sequoia_draw::Path;
        let style = self.stroke_style(stroke);
        let mut path = Path::new();
        let global = self.to_global_rect(rect);
        let radius = radius * self.unit_scale();
        if radius > 0.0 {
            path.rounded_rect(global, radius);
        } else {
            path.rect(global);
        }
        let bounds = self.ctx.stroke(&path, &style, color);
        self.to_local_bounds(bounds)
    }

    pub fn polygon(&mut self, points: &[Point], color: Color) -> Rect {
        if points.len() < 3 || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let global: Vec<Point> = points.iter().map(|p| self.to_global_point(*p)).collect();
        let bounds = self.ctx.polygon(&global, color);
        self.to_local_bounds(bounds)
    }

    pub fn ellipse(&mut self, center: Point, rx: f32, ry: f32, color: Color) -> Rect {
        if !(rx > 0.0) || !(ry > 0.0) || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let kx = self.transform.apply_vec(Vec2::new(1.0, 0.0)).length();
        let ky = self.transform.apply_vec(Vec2::new(0.0, 1.0)).length();
        let bounds = self
            .ctx
            .ellipse(self.to_global_point(center), rx * kx, ry * ky, color);
        self.to_local_bounds(bounds)
    }

    /// Draws a single line with `baseline` as the text baseline.
    ///
    /// The font size scales with the active `with_transform` scale so text
    /// zooms with the canvas instead of staying at a fixed pixel size.
    pub fn text(&mut self, text: &str, baseline: Point, size: f32, color: Color) {
        if text.is_empty() || !(size > 0.0) || color.a <= 0.0 {
            return;
        }
        let g = self.to_global_point(baseline);
        self.ctx
            .draw_text(text, (g.x, g.y), size * self.unit_scale(), color);
    }

    /// Draws a single line with `top_left` at the top-left of its line box.
    ///
    /// The font size scales with the active `with_transform` scale.
    pub fn text_tl(&mut self, text: &str, top_left: Point, size: f32, color: Color) {
        let k = self.unit_scale();
        if k <= 0.0 {
            return;
        }
        let ascent = self.ctx.text_metrics(size * k).ascent / k;
        let baseline = Point::new(top_left.x, top_left.y + ascent);
        self.text(text, baseline, size, color);
    }

    /// Vertical metrics for the default font at `size`.
    pub fn text_metrics(&mut self, size: f32) -> crate::TextMetrics {
        self.ctx.text_metrics(size)
    }

    pub fn text_tl_rotated(
        &mut self,
        text: &str,
        top_left: Point,
        size: f32,
        color: Color,
        degrees: f32,
        pivot: Point,
    ) {
        let pivot = self.to_global_point(pivot);
        let t = Transform::rotate_around_degrees(degrees, pivot);
        self.push_list_transform(t);
        self.text_tl(text, top_left, size, color);
        self.pop_list_transform();
    }

    pub fn text_styled(
        &mut self,
        text: &str,
        baseline: Point,
        size: f32,
        weight: FontWeight,
        color: Color,
    ) {
        if text.is_empty() || !(size > 0.0) || color.a <= 0.0 {
            return;
        }
        let g = self.to_global_point(baseline);
        self.ctx
            .draw_text_weighted(text, (g.x, g.y), size * self.unit_scale(), weight, color);
    }

    /// Measures `text` in local coordinates, including the transform scale.
    pub fn text_width(&mut self, text: &str, size: f32) -> f32 {
        if text.is_empty() || !(size > 0.0) {
            return 0.0;
        }
        let k = self.unit_scale();
        if k <= 0.0 {
            return 0.0;
        }
        self.ctx.text_width(text, size * k) / k
    }

    pub fn text_width_weighted(&mut self, text: &str, size: f32, weight: FontWeight) -> f32 {
        if text.is_empty() || !(size > 0.0) {
            return 0.0;
        }
        let k = self.unit_scale();
        if k <= 0.0 {
            return 0.0;
        }
        self.ctx.text_width_weighted(text, size * k, weight) / k
    }

    pub fn text_center_x(&mut self, text: &str, center_x: f32, top: f32, size: f32, color: Color) {
        let width = self.text_width(text, size);
        self.text_tl(text, Point::new(center_x - width * 0.5, top), size, color);
    }

    /// Shapes `text` wrapped to `max_width` (local coordinates,
    /// transform scale applied), for advanced callers that need line
    /// metrics or glyph runs via the shaped result.
    pub fn shape_wrapped(&mut self, text: &str, size: f32, max_width: f32) -> Rc<ShapedText> {
        let k = self.unit_scale();
        let shaped_size = if k > 0.0 { size * k } else { size };
        self.ctx.text.shape_wrapped(
            text,
            shaped_size.max(0.0),
            FontWeight::NORMAL,
            max_width.max(0.0) * k,
            WrapMode::Word,
        )
    }

    /// Measures `text` wrapped to `max_width` (local coordinates):
    /// returns `(width, height)` of the laid-out block.
    pub fn measure_wrapped(&mut self, text: &str, size: f32, max_width: f32) -> (f32, f32) {
        if text.is_empty() || !(size > 0.0) {
            return (0.0, 0.0);
        }
        let k = self.unit_scale();
        if k <= 0.0 {
            return (0.0, 0.0);
        }
        let shaped = self.shape_wrapped(text, size, max_width);
        (shaped.width() / k, shaped.height() / k)
    }

    /// Draws `text` word-wrapped to `max_width` (local coordinates)
    /// with its first line box at `top_left`. Returns the height used.
    pub fn text_wrapped(
        &mut self,
        text: &str,
        top_left: Point,
        size: f32,
        max_width: f32,
        color: Color,
    ) -> f32 {
        if text.is_empty() || !(size > 0.0) || color.a <= 0.0 {
            return 0.0;
        }
        let k = self.unit_scale();
        if k <= 0.0 {
            return 0.0;
        }
        let ascent_local = self.ctx.text_metrics(size * k).ascent / k;
        let baseline = Point::new(top_left.x, top_left.y + ascent_local);
        let g = self.to_global_point(baseline);
        let shaped = self.shape_wrapped(text, size, max_width);
        let height = shaped.height() / k;
        self.ctx.draw_text_wrapped(
            text,
            (g.x, g.y),
            size * k,
            FontWeight::NORMAL,
            max_width.max(0.0) * k,
            WrapMode::Word,
            color,
        );
        height
    }

    /// Draws `text` word-wrapped to `max_width` with explicit font
    /// weight, letter spacing, family, italic style and line-height
    /// factor. Returns the height used.
    #[allow(clippy::too_many_arguments)]
    pub fn text_wrapped_styled(
        &mut self,
        text: &str,
        top_left: Point,
        size: f32,
        max_width: f32,
        color: Color,
        weight: FontWeight,
        spacing: f32,
        family: Option<&str>,
        italic: bool,
        line_height: f32,
    ) -> f32 {
        if text.is_empty() || !(size > 0.0) || color.a <= 0.0 {
            return 0.0;
        }
        let k = self.unit_scale();
        if k <= 0.0 {
            return 0.0;
        }
        let ascent_local = self.ctx.text_metrics(size * k).ascent / k;
        let baseline = Point::new(top_left.x, top_left.y + ascent_local);
        let g = self.to_global_point(baseline);
        let shaped = self.ctx.text.shape_wrapped_styled_spaced_lh(
            text,
            size * k,
            weight,
            max_width.max(0.0) * k,
            WrapMode::Word,
            spacing,
            family,
            if italic {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            },
            LineHeight::Factor(line_height.clamp(0.1, 10.0)),
        );
        let height = shaped.height() / k;
        self.ctx
            .text
            .draw(&shaped, (g.x, g.y), color, self.ctx.list);
        height
    }

    pub fn text_center(&mut self, rect: Rect, text: &str, size: f32, color: Color) {
        let k = self.unit_scale();
        if k <= 0.0 {
            return;
        }
        let metrics = self.ctx.measure_text(text, size * k);
        let width = metrics.width / k;
        let height = metrics.height / k;
        let top = rect.top() + (rect.size.height - height) * 0.5;
        self.text_tl(
            text,
            Point::new(rect.center().x - width * 0.5, top),
            size,
            color,
        );
    }

    pub fn image(&mut self, rect: Rect, uv: [f32; 4], source: ImageSource) -> Rect {
        if rect.is_empty() {
            return Rect::ZERO;
        }
        let global = self.to_global_rect(rect);
        self.ctx.list.push_image(global, uv, source);
        rect
    }

    pub fn pixels(&mut self, rect: Rect, pixels: &Pixels) -> Rect {
        let full = Rect::from_xywh(0.0, 0.0, pixels.width() as f32, pixels.height() as f32);
        self.pixels_region_sampled(rect, pixels, full, ImageSampling::Linear)
    }

    pub fn pixels_nearest(&mut self, rect: Rect, pixels: &Pixels) -> Rect {
        let full = Rect::from_xywh(0.0, 0.0, pixels.width() as f32, pixels.height() as f32);
        self.pixels_region_sampled(rect, pixels, full, ImageSampling::Nearest)
    }

    pub fn pixels_region(&mut self, dst: Rect, pixels: &Pixels, src: Rect) -> Rect {
        self.pixels_region_sampled(dst, pixels, src, ImageSampling::Linear)
    }

    fn pixels_region_sampled(
        &mut self,
        dst: Rect,
        pixels: &Pixels,
        src: Rect,
        sampling: ImageSampling,
    ) -> Rect {
        if dst.is_empty() {
            return Rect::ZERO;
        }
        let Some(uv) = Self::pixel_uv(pixels.width(), pixels.height(), src) else {
            return Rect::ZERO;
        };
        let global = self.to_global_rect(dst);
        self.ctx
            .list
            .push_image_sampled(global, uv, pixels.to_source(), sampling);
        dst
    }

    pub fn pixel_uv(width: u32, height: u32, src: Rect) -> Option<[f32; 4]> {
        if width == 0 || height == 0 {
            return None;
        }
        let (w, h) = (width as f32, height as f32);
        let x0 = src.left().clamp(0.0, w);
        let y0 = src.top().clamp(0.0, h);
        let x1 = src.right().clamp(0.0, w);
        let y1 = src.bottom().clamp(0.0, h);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some([x0 / w, y0 / h, x1 / w, y1 / h])
    }

    /// Maps `rect` onto an offscreen target that was rendered at `group`.
    ///
    /// A target captures the whole group area, so drawing it into a smaller
    /// rect with `[0.0, 0.0, 1.0, 1.0]` squeezes the entire target into that
    /// rect. These coordinates sample only the part of the target under
    /// `rect`, which is what [`Painter::group`] users need.
    #[must_use]
    pub fn target_uv(group: Size, rect: Rect) -> [f32; 4] {
        if group.width <= 0.0 || group.height <= 0.0 || rect.is_empty() {
            return [0.0, 0.0, 1.0, 1.0];
        }
        [
            (rect.left() / group.width).clamp(0.0, 1.0),
            (rect.top() / group.height).clamp(0.0, 1.0),
            (rect.right() / group.width).clamp(0.0, 1.0),
            (rect.bottom() / group.height).clamp(0.0, 1.0),
        ]
    }

    pub fn pixel_at(rect: Rect, width: u32, height: u32, p: Point) -> Option<(i32, i32)> {
        if width == 0 || height == 0 || rect.is_empty() {
            return None;
        }
        let fx = (p.x - rect.left()) / rect.size.width * width as f32;
        let fy = (p.y - rect.top()) / rect.size.height * height as f32;
        if !fx.is_finite() || !fy.is_finite() || fx < 0.0 || fy < 0.0 {
            return None;
        }
        if fx >= width as f32 || fy >= height as f32 {
            return None;
        }
        Some((fx.floor() as i32, fy.floor() as i32))
    }

    pub fn knob(&mut self, center: Point, radius: f32, fill: Color) -> Rect {
        if !(radius > 0.0) || !radius.is_finite() {
            return Rect::ZERO;
        }
        let outer = self.circle(center, radius, Fill::solid(Color::WHITE));
        let inner_r = radius - 2.0;
        if inner_r > 0.0 {
            let inner = self.circle(center, inner_r, Fill::solid(fill));
            outer.union(inner)
        } else {
            outer
        }
    }

    pub fn sv_field(&mut self, rect: Rect, hue01: f32) -> Rect {
        if rect.is_empty() {
            return Rect::ZERO;
        }
        let h = hue01.clamp(0.0, 1.0);
        self.fill(rect, Fill::solid(Color::from_hsva(h, 1.0, 1.0, 1.0)));
        self.fill(
            rect,
            Fill::horizontal(GradientStops::two(
                Color::WHITE,
                Color::rgba(1.0, 1.0, 1.0, 0.0),
            )),
        );
        self.fill(
            rect,
            Fill::vertical(GradientStops::two(
                Color::rgba(0.0, 0.0, 0.0, 0.0),
                Color::BLACK,
            )),
        );
        rect
    }

    /// Returns the blend mode used by subsequent shader draws and blits.
    #[must_use]
    pub fn current_blend(&self) -> sequoia_core::BlendMode {
        self.current_blend
    }

    /// Runs `f` with `mode` as the blend mode for shader draws and blits.
    pub fn with_blend<R>(
        &mut self,
        mode: sequoia_core::BlendMode,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let previous = self.current_blend;
        self.current_blend = mode;
        let result = f(self);
        self.current_blend = previous;
        result
    }

    /// Renders `f` into a new offscreen target.
    ///
    /// The target is transparent when `f` starts painting into it. Use the
    /// returned handle as a shader input ([`sequoia_core::TexInput::Target`]) or
    /// composite it with [`Painter::blit`].
    pub fn group<R>(
        &mut self,
        size: Size,
        blend: sequoia_core::BlendMode,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (sequoia_core::RenderTargetId, R) {
        self.group_with_format(size, blend, TargetFormat::Rgba8, f)
    }

    /// Renders `f` into a new offscreen target with an explicit pixel format.
    ///
    /// [`TargetFormat::Rgba16Float`] keeps sub-8-bit precision across many
    /// blended layers; use the returned handle as a shader input and tone-map
    /// it when presenting to the window.
    pub fn group_with_format<R>(
        &mut self,
        size: Size,
        blend: sequoia_core::BlendMode,
        format: TargetFormat,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (sequoia_core::RenderTargetId, R) {
        let target = self.ctx.list.begin_target_with_format(size, blend, format);
        let result = f(self);
        self.ctx.list.end_target(target);
        (target, result)
    }

    /// Renders `f` into a persistent target the caller owns.
    ///
    /// Unlike [`Painter::group`], the handle is supplied by the caller and the
    /// target keeps its pixels between frames: the renderer clears it the first
    /// time it sees `target` and loads it afterwards. Draw the result with
    /// [`Painter::blit`]. Use this for layers that accumulate edits, such as
    /// brush strokes.
    pub fn persistent_group<R>(
        &mut self,
        target: sequoia_core::RenderTargetId,
        size: Size,
        format: TargetFormat,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let _ = self.ctx.list.begin_persistent_target(target, size, format);
        let result = f(self);
        self.ctx.list.end_target(target);
        result
    }

    /// Clears a persistent target without drawing into it this frame.
    ///
    /// Use it to reset a layer created with [`Painter::persistent_group`]; the
    /// next frame starts from a transparent texture again.
    pub fn clear_layer(
        &mut self,
        target: sequoia_core::RenderTargetId,
        size: Size,
        format: TargetFormat,
    ) {
        self.ctx.list.clear_target(target, size, format);
    }

    /// Marks the part of the innermost open target that changed this frame.
    ///
    /// The renderer narrows the target pass to this rectangle, so a persistent
    /// layer that received a few new strokes does not shade its whole texture.
    /// Only persistent targets use damage; frame-local targets are cleared and
    /// fully redrawn anyway. Damage from several calls is merged.
    pub fn damage(&mut self, rect: Rect) {
        self.ctx.list.damage_target(self.to_global_rect(rect));
    }

    /// Copies a finished offscreen target into the current pass.
    ///
    /// `uv` is `[u0, v0, u1, v1]`; `[0.0, 0.0, 1.0, 1.0]` copies the whole
    /// target. The current blend mode from [`Painter::with_blend`] applies.
    pub fn blit(&mut self, target: sequoia_core::RenderTargetId, rect: Rect, uv: [f32; 4]) -> Rect {
        if rect.is_empty() {
            return Rect::ZERO;
        }
        let global = self.to_global_rect(rect);
        self.ctx
            .list
            .push_blit(global, uv, target, self.current_blend);
        rect
    }

    pub fn shadow(
        &mut self,
        rect: Rect,
        radius: f32,
        blur: f32,
        spread: f32,
        offset: Vec2,
        color: Color,
    ) -> Rect {
        let k = self.unit_scale();
        if rect.is_empty() || color.a <= 0.0 || !blur.is_finite() || blur < 0.0 || k <= 0.0 {
            return Rect::ZERO;
        }
        let global = self.to_global_rect(rect);
        let spread = if spread.is_finite() { spread * k } else { 0.0 };
        let shadow = Shadow {
            rect: global,
            color,
            radius: (radius * k).max(0.0),
            blur: blur * k,
            spread,
            offset: Vec2::new(offset.x * k, offset.y * k),
            inset: false,
        };
        let bounds = shadow.bounds();
        self.ctx.list.push_shadow(shadow);
        bounds
    }

    pub fn filter<R>(
        &mut self,
        rect: Rect,
        radius: f32,
        blur: f32,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let k = self.unit_scale();
        if rect.is_empty() || !(blur > 0.0) || !blur.is_finite() || k <= 0.0 {
            return f(self);
        }
        let margin = blur * k;
        let global = self.to_global_rect(rect);
        let global = Rect::from_xywh(
            global.left() - margin,
            global.top() - margin,
            global.size.width + margin * 2.0,
            global.size.height + margin * 2.0,
        );
        let Some(handle) = self.ctx.list.push_filter_begin(
            global,
            (radius * k).max(0.0) + margin,
            blur * k,
            SpanMask::None,
        ) else {
            return f(self);
        };
        let result = f(self);
        self.ctx.list.push_filter_end(handle);
        result
    }

    /// Pushes a typed shader draw generated by [`sequoia_shader::shader`].
    ///
    /// Texture names must match the `Sampler2D`/`Sampler3D` parameters of the
    /// shader. Inputs may be images, offscreen targets, or `.cube` LUTs
    /// ([`sequoia_core::ImageSource::Cube`]). Missing inputs sample an opaque
    /// white texture. The shader must have been registered under
    /// `S::NAME` (see `App::shader_type`).
    pub fn shader<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        inputs: &[(&str, sequoia_core::TexInput)],
    ) -> Rect {
        self.shader_at(shader, rect, [0.0, 0.0, 1.0, 1.0], inputs)
    }

    /// Pushes a typed shader draw with explicit texture coordinates.
    ///
    /// `uv` is `[u0, v0, u1, v1]`. Use [`Painter::group`] to produce target
    /// inputs. Returns [`Rect::ZERO`] when the shader is not registered.
    pub fn shader_at<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        uv: [f32; 4],
        inputs: &[(&str, sequoia_core::TexInput)],
    ) -> Rect {
        if self.push_shader_draw(shader, rect, uv, inputs, None) {
            rect
        } else {
            Rect::ZERO
        }
    }

    /// Pushes a typed shader draw and reports whether it was recorded.
    ///
    /// Unlike [`Painter::shader`], a missing registration is visible to the
    /// caller, which makes optional effect chains and tests explicit.
    pub fn try_shader<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        inputs: &[(&str, sequoia_core::TexInput)],
    ) -> bool {
        self.push_shader_draw(shader, rect, [0.0, 0.0, 1.0, 1.0], inputs, None)
    }

    /// Records a shader draw with explicit texture coordinates.
    pub fn try_shader_at<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        uv: [f32; 4],
        inputs: &[(&str, sequoia_core::TexInput)],
    ) -> bool {
        self.push_shader_draw(shader, rect, uv, inputs, None)
    }

    /// Records a shader draw with an explicit blend mode.
    pub fn try_shader_with_blend<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        textures: &[(&str, sequoia_core::TexInput)],
        blend: sequoia_core::BlendMode,
    ) -> bool {
        self.push_shader_draw(shader, rect, [0.0, 0.0, 1.0, 1.0], textures, Some(blend))
    }

    /// Records a shader draw with explicit texture coordinates and blend mode.
    pub fn try_shader_at_with_blend<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        uv: [f32; 4],
        textures: &[(&str, sequoia_core::TexInput)],
        blend: sequoia_core::BlendMode,
    ) -> bool {
        self.push_shader_draw(shader, rect, uv, textures, Some(blend))
    }

    /// Pushes a typed shader draw with an explicit blend mode.
    pub fn shader_with_blend<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        textures: &[(&str, sequoia_core::TexInput)],
        blend: sequoia_core::BlendMode,
    ) -> Rect {
        if self.push_shader_draw(shader, rect, [0.0, 0.0, 1.0, 1.0], textures, Some(blend)) {
            rect
        } else {
            Rect::ZERO
        }
    }

    fn push_shader_draw<S: sequoia_shader::SequoiShader>(
        &mut self,
        shader: S,
        rect: Rect,
        uv: [f32; 4],
        inputs: &[(&str, sequoia_core::TexInput)],
        blend: Option<sequoia_core::BlendMode>,
    ) -> bool {
        use sequoia_core::ShaderDraw;
        use std::sync::Arc;

        if rect.is_empty() {
            return false;
        }
        let Some(shader_id) = self.ctx.runtime().shader_id(S::NAME) else {
            log::warn!("Painter::shader: shader `{}` is not registered", S::NAME);
            return false;
        };
        let mut uniforms = Vec::with_capacity(S::UNIFORM_SIZE);
        shader.encode_uniforms(&mut uniforms);
        let mut bindings = Vec::new();
        for (slot, name) in S::TEXTURES
            .iter()
            .enumerate()
            .take(sequoia_shader::MAX_TEXTURES)
        {
            let Some((_, input)) = inputs.iter().find(|(key, _)| key == name) else {
                continue;
            };
            bindings.push((slot as u32, input.clone()));
        }
        for (name, _) in inputs {
            if !S::TEXTURES.contains(name) {
                log::warn!(
                    "Painter::shader: shader `{}` has no texture input named `{name}`",
                    S::NAME
                );
            }
        }
        let global = self.to_global_rect(rect);
        let draw = ShaderDraw {
            rect: global,
            uv,
            shader: shader_id,
            uniforms: Arc::from(uniforms),
            textures: Arc::from(bindings),
            blend: blend.unwrap_or(self.current_blend),
            opacity: 1.0,
        };
        self.ctx.list.push_shader(draw);
        true
    }

    pub fn grid(&mut self, step: f32, color: Color) -> u32 {
        self.grid_offset(step, Vec2::ZERO, color)
    }

    pub fn grid_offset(&mut self, step: f32, offset: Vec2, color: Color) -> u32 {
        if step <= 0.0 || color.a <= 0.0 || self.size.width <= 0.0 || self.size.height <= 0.0 {
            return 0;
        }
        let mut drawn = 0u32;
        let ox = offset.x.rem_euclid(step);
        let oy = offset.y.rem_euclid(step);
        let w = self.size.width;
        let h = self.size.height;
        let mut x = ox;
        while x < w {
            self.fill(Rect::from_xywh(x, 0.0, 1.0, h), Fill::solid(color));
            drawn += 1;
            if drawn > 4096 {
                break;
            }
            x += step;
        }
        let mut y = oy;
        while y < h {
            self.fill(Rect::from_xywh(0.0, y, w, 1.0), Fill::solid(color));
            drawn += 1;
            if drawn > 8192 {
                break;
            }
            y += step;
        }
        drawn
    }

    pub fn axes(&mut self, origin: Point, color: Color, width: f32) -> Rect {
        if !(width > 0.0) || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let stroke = BrushStroke::new(width);
        let w = self.size.width;
        let h = self.size.height;
        let a = self.line(
            Point::new(0.0, origin.y),
            Point::new(w, origin.y),
            stroke,
            color,
        );
        let b = self.line(
            Point::new(origin.x, 0.0),
            Point::new(origin.x, h),
            stroke,
            color,
        );
        a.union(b)
    }

    pub fn frame(&mut self, rect: Rect, color: Color, width: f32) -> Rect {
        self.rect_outline(rect, 0.0, BrushStroke::new(width), color)
    }

    pub fn cross(&mut self, center: Point, half: f32, width: f32, color: Color) -> Rect {
        if !(half > 0.0) || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let s = BrushStroke::round(width);
        let a = self.line(
            Point::new(center.x - half, center.y),
            Point::new(center.x + half, center.y),
            s,
            color,
        );
        let b = self.line(
            Point::new(center.x, center.y - half),
            Point::new(center.x, center.y + half),
            s,
            color,
        );
        a.union(b)
    }

    pub fn marquee(&mut self, a: Point, b: Point, fill: Fill, outline: Color) -> Rect {
        let rect = Rect::from_xywh(
            a.x.min(b.x),
            a.y.min(b.y),
            (a.x - b.x).abs(),
            (a.y - b.y).abs(),
        );
        if rect.is_empty() {
            return Rect::ZERO;
        }
        self.fill(rect, fill);
        self.rect_outline(rect, 0.0, BrushStroke::new(1.0), outline);
        rect
    }

    pub fn ellipse_outline(
        &mut self,
        center: Point,
        rx: f32,
        ry: f32,
        stroke: BrushStroke,
        color: Color,
    ) -> Rect {
        if !(rx > 0.0) || !(ry > 0.0) || !stroke.is_visible() || color.a <= 0.0 {
            return Rect::ZERO;
        }
        use sequoia_draw::Path;
        let style = self.stroke_style(stroke);
        let kx = self.transform.apply_vec(Vec2::new(1.0, 0.0)).length();
        let ky = self.transform.apply_vec(Vec2::new(0.0, 1.0)).length();
        let mut path = Path::new();
        path.ellipse(self.to_global_point(center), rx * kx, ry * ky);
        let bounds = self.ctx.stroke(&path, &style, color);
        self.to_local_bounds(bounds)
    }

    pub fn capsule(&mut self, from: Point, to: Point, radius: f32, color: Color) -> Rect {
        if !(radius > 0.0) || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let bounds = self.ctx.capsule(
            self.to_global_point(from),
            self.to_global_point(to),
            radius,
            color,
        );
        self.to_local_bounds(bounds)
    }

    pub fn arrow(
        &mut self,
        from: Point,
        to: Point,
        width: f32,
        head_len: f32,
        head_width: f32,
        color: Color,
    ) -> Rect {
        if color.a <= 0.0 {
            return Rect::ZERO;
        }
        let bounds = self.ctx.arrow(
            self.to_global_point(from),
            self.to_global_point(to),
            width,
            head_len,
            head_width,
            color,
        );
        self.to_local_bounds(bounds)
    }

    pub fn x_marker(&mut self, center: Point, half: f32, width: f32, color: Color) -> Rect {
        if !(half > 0.0) || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let bounds = self
            .ctx
            .x_marker(self.to_global_point(center), half, width, color);
        self.to_local_bounds(bounds)
    }

    pub fn regular_polygon(
        &mut self,
        center: Point,
        radius: f32,
        sides: u32,
        rotation_deg: f32,
        color: Color,
    ) -> Rect {
        if !(radius > 0.0) || sides < 3 || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let bounds = self.ctx.regular_polygon(
            self.to_global_point(center),
            radius,
            sides,
            rotation_deg,
            color,
        );
        self.to_local_bounds(bounds)
    }

    pub fn star(
        &mut self,
        center: Point,
        outer_r: f32,
        inner_r: f32,
        points: u32,
        rotation_deg: f32,
        color: Color,
    ) -> Rect {
        if !(outer_r > 0.0) || !(inner_r > 0.0) || points < 2 || color.a <= 0.0 {
            return Rect::ZERO;
        }
        let bounds = self.ctx.star(
            self.to_global_point(center),
            outer_r,
            inner_r,
            points,
            rotation_deg,
            color,
        );
        self.to_local_bounds(bounds)
    }

    pub fn dots(&mut self, step: f32, offset: Vec2, radius: f32, color: Color) -> u32 {
        if step <= 0.0 || !(radius > 0.0) || color.a <= 0.0 {
            return 0;
        }
        if self.size.width <= 0.0 || self.size.height <= 0.0 {
            return 0;
        }
        let mut n = 0u32;
        let ox = offset.x.rem_euclid(step);
        let oy = offset.y.rem_euclid(step);
        let mut y = oy;
        while y < self.size.height {
            let mut x = ox;
            while x < self.size.width {
                self.circle(Point::new(x, y), radius, Fill::solid(color));
                n += 1;
                if n > 16384 {
                    return n;
                }
                x += step;
            }
            y += step;
        }
        n
    }

    pub fn grid_split(
        &mut self,
        step: f32,
        every: u32,
        offset: Vec2,
        minor: Color,
        major: Color,
    ) -> u32 {
        if step <= 0.0 || every == 0 {
            return 0;
        }
        if self.size.width <= 0.0 || self.size.height <= 0.0 {
            return 0;
        }
        let every = every.max(1);
        let mut drawn = 0u32;
        let ox = offset.x.rem_euclid(step);
        let oy = offset.y.rem_euclid(step);
        let w = self.size.width;
        let h = self.size.height;
        let mut i = 0u32;
        let mut x = ox;
        while x < w {
            let c = if i % every == every - 1 { major } else { minor };
            self.fill(Rect::from_xywh(x, 0.0, 1.0, h), Fill::solid(c));
            drawn += 1;
            if drawn > 4096 {
                break;
            }
            x += step;
            i += 1;
        }
        let mut j = 0u32;
        let mut y = oy;
        while y < h {
            let c = if j % every == every - 1 { major } else { minor };
            self.fill(Rect::from_xywh(0.0, y, w, 1.0), Fill::solid(c));
            drawn += 1;
            if drawn > 8192 {
                break;
            }
            y += step;
            j += 1;
        }
        drawn
    }

    pub fn clipped<R>(&mut self, rect: Rect, f: impl FnOnce(&mut Self) -> R) -> R {
        let global = self.to_global_rect(rect);
        self.ctx.list.push_clip(global);
        let r = f(self);
        self.ctx.list.pop_clip();
        r
    }

    pub fn clipped_rounded<R>(
        &mut self,
        rect: Rect,
        radius: f32,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let global = self.to_global_rect(rect);
        self.ctx.push_rounded_clip(global, radius);
        let r = f(self);
        self.ctx.pop_clip();
        r
    }

    fn push_gradient(
        &mut self,
        rect: Rect,
        radius: f32,
        kind: GradientKind,
        stops: GradientStops,
    ) -> Rect {
        if stops.len() <= sequoia_core::MAX_GRADIENT_STOPS {
            let global = self.to_global_rect(rect);
            self.ctx.list.push_gradient(global, radius, kind, stops);
            return rect;
        }

        self.push_gradient_bands(rect, radius, kind, stops)
    }

    fn push_gradient_bands(
        &mut self,
        rect: Rect,
        shape_radius: f32,
        kind: GradientKind,
        stops: GradientStops,
    ) -> Rect {
        const RADIAL_BANDS: usize = 64;
        let vertical = match kind {
            GradientKind::Linear { angle_deg } => {
                let (dx, dy) = GradientKind::Linear { angle_deg }.direction();
                dy.abs() >= dx.abs()
            }
            GradientKind::Radial { .. } => true,
        };
        let global = self.to_global_rect(rect);
        let mut bounds = Rect::ZERO;
        match kind {
            GradientKind::Radial { radius } => {
                let center = Point::new(
                    global.left() + global.size.width * 0.5,
                    global.top() + global.size.height * 0.5,
                );
                let extent = if radius > 0.0 {
                    radius
                } else {
                    global.size.width.hypot(global.size.height) * 0.5
                };
                if extent <= 0.0 {
                    return Rect::ZERO;
                }
                if shape_radius > 0.0 {
                    self.ctx.push_rounded_clip(global, shape_radius);
                } else {
                    self.ctx.list.push_clip(global);
                }
                for i in (0..RADIAL_BANDS).rev() {
                    let t0 = i as f32 / RADIAL_BANDS as f32;
                    let t1 = (i + 1) as f32 / RADIAL_BANDS as f32;
                    let [r, g, b, a] = stops.sample_linear((t0 + t1) * 0.5);
                    let color = Color { r, g, b, a }.from_linear();
                    let r1 = extent * t1;
                    let band = Rect::from_xywh(center.x - r1, center.y - r1, r1 * 2.0, r1 * 2.0);
                    self.ctx.list.push_quad(band, color, r1);
                }
                self.ctx.pop_clip();
                bounds = global;
            }
            GradientKind::Linear { .. } => {
                let extent = if vertical {
                    global.size.height
                } else {
                    global.size.width
                };
                let bands = (extent.ceil() as usize).clamp(1, 256);
                let scale = {
                    let s = self.ctx.scale_factor();
                    if s.is_finite() && s > 0.0 { s } else { 1.0 }
                };
                let origin = if vertical {
                    global.top()
                } else {
                    global.left()
                };
                let edges =
                    crate::paint_draw::band_edges(origin, extent, bands, 1.0 / scale, 0.5 / scale);
                for (i, (lo, hi)) in edges.into_iter().enumerate() {
                    let t = (i as f32 + 0.5) / bands as f32;
                    let [r, g, b, a] = stops.sample_linear(t);
                    let color = Color { r, g, b, a }.from_linear();
                    let band = if vertical {
                        Rect::from_xywh(global.left(), lo, global.size.width, hi - lo)
                    } else {
                        Rect::from_xywh(lo, global.top(), hi - lo, global.size.height)
                    };
                    self.ctx.list.push_quad(band, color, 0.0);
                    bounds = bounds.union(band);
                }
            }
        }
        if bounds.is_empty() {
            return Rect::ZERO;
        }

        Rect::from_xywh(
            bounds.left() - self.origin.x,
            bounds.top() - self.origin.y,
            bounds.size.width,
            bounds.size.height,
        )
    }

    fn to_local_bounds(&self, bounds: Rect) -> Rect {
        if bounds.is_empty() {
            return Rect::ZERO;
        }
        let r = Rect::from_xywh(
            bounds.left() - self.origin.x,
            bounds.top() - self.origin.y,
            bounds.size.width,
            bounds.size.height,
        );

        match self.transform.inverse() {
            Some(inv) => inv.apply_rect_aabb(r),
            None => Rect::ZERO,
        }
    }
}
