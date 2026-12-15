use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use sequoia_buffer::{SpanAttr, StyledSpan};
use sequoia_core::{Color, Edges, Length, Point, Rect, Size, Vec2};
use sequoia_input::{
    CursorIcon, Event, EventPhase, ImeEvent, Key, KeyEvent, Modifiers, PointerButton, PointerEvent,
};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_style::{TextAreaStyle, Theme, VisualState};
use sequoia_text::{RichAlign, styled_spans_to_text_spans};
use sequoia_view::{AnyView, EventCtx, FontWeight, PaintCtx, Unit, View, WrapMode};

use crate::buffer::{BufferEngine, StyledDoc};
use crate::clipboard::SharedClipboard;

#[derive(Clone)]
pub(crate) enum DocSource {
    Plain(Signal<String>),
    Styled(Signal<StyledDoc>),
}

impl DocSource {
    fn ensure(&self, engine: &mut BufferEngine) -> bool {
        match self {
            DocSource::Plain(s) => engine.ensure(s),
            DocSource::Styled(s) => engine.ensure_styled(s),
        }
    }

    fn commit(&self, engine: &mut BufferEngine) {
        match self {
            DocSource::Plain(s) => engine.commit(s),
            DocSource::Styled(s) => engine.commit_styled(s),
        }
    }

    fn get_text(&self) -> String {
        match self {
            DocSource::Plain(s) => s.get_untracked(),
            DocSource::Styled(s) => s.get_untracked().text,
        }
    }

    fn set_text(&self, text: String) {
        match self {
            DocSource::Plain(s) => s.set(text),

            DocSource::Styled(s) => s.set(StyledDoc {
                text,
                spans: Vec::new(),
            }),
        }
    }

    fn track(&self) {
        match self {
            DocSource::Plain(s) => {
                let _ = s.get();
            }
            DocSource::Styled(s) => {
                let _ = s.get();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Caret {
    offset: usize,
    anchor: Option<usize>,
}

impl Caret {
    fn collapsed(pos: usize) -> Self {
        Self {
            offset: pos,
            anchor: None,
        }
    }

    fn ends(&self) -> (usize, usize) {
        match self.anchor {
            Some(a) => (a.min(self.offset), a.max(self.offset)),
            None => (self.offset, self.offset),
        }
    }

    fn selected(&self) -> Option<(usize, usize)> {
        let (a, b) = self.ends();
        if a < b { Some((a, b)) } else { None }
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        if extend {
            let anchor = self.anchor.unwrap_or(self.offset);
            self.anchor = Some(anchor);
            self.offset = pos;
            if self.anchor == Some(self.offset) {
                self.anchor = None;
            }
        } else {
            self.offset = pos;
            self.anchor = None;
        }
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub struct TextArea {
    source: DocSource,
    placeholder: String,
    max_length: Option<usize>,
    max_lines: Option<usize>,
    min_lines: usize,
    font_size: Option<f32>,
    weight: Option<FontWeight>,
    text_color: Option<Color>,
    placeholder_color: Option<Color>,
    background: Option<Color>,
    border_color: Option<Color>,
    border_width: Option<f32>,
    radius: Option<f32>,
    line_height_factor: Option<f32>,
    current_line: Option<Color>,
    highlight_current_line: bool,
    pad_x: f32,
    pad_y: f32,
    line_numbers: bool,
    gutter_bg: Option<Color>,
    gutter_color: Option<Color>,
    indent: String,
    auto_indent: bool,
    editable: bool,
    soft_wrap: bool,
    wrap_mode: WrapMode,
    disabled: bool,
    error: bool,
    autofocus: bool,
    accept_tab: bool,
    appearance: Option<TextAreaStyle>,
    style: LayoutStyle,
    margin: Edges,

    revision: Signal<u32>,

    state: Rc<RefCell<AreaState>>,

    on_edit_start: Option<Rc<dyn Fn()>>,
    on_edit_end: Option<Rc<dyn Fn(String)>>,
    on_scroll: Option<Rc<dyn Fn(Vec2)>>,
    /// Fired (from paint, so at most once per frame) whenever the main
    /// caret's char offset changed since the last notification.
    /// Intended for editor integrations: completion popups, status-bar
    /// line/col readouts, live diagnostics.
    on_caret_change: Option<Rc<dyn Fn(&TextArea, usize)>>,
    /// Fired on pointer move (button not pressed) with the char offset
    /// under the pointer, for hover lookups. Not fired on pointer exit.
    on_hover_offset: Option<Rc<dyn Fn(Option<usize>)>>,
    /// Inspect a key event before any built-in handling (shortcuts,
    /// clipboard, editing keys). Return `true` to consume the key.
    /// The `&TextArea` argument lets the hook call [`TextArea::handle`]
    /// / [`TextArea::replace_range`] (e.g. accepting a completion).
    on_key_preview: Option<Rc<dyn Fn(&TextArea, &KeyEvent) -> bool>>,
}

const DEFAULT_PAD_X: f32 = 6.0;
const DEFAULT_PAD_Y: f32 = 6.0;
const DEFAULT_LINE_HEIGHT: f32 = 1.35;
const DEFAULT_INDENT: &str = "    ";
const DEFAULT_MIN_LINES: usize = 3;
const CARET_W: f32 = 1.5;
const SCROLL_MARGIN: f32 = 2.0;

#[derive(Clone)]
struct AreaState {
    carets: Vec<Caret>,

    goal_x: Option<f32>,
    scroll: Vec2,
    viewport: Size,

    content: Size,
    layout: Option<Rc<VisualLayout>>,
    preedit: String,
    preedit_cursor: Option<(usize, usize)>,
    caret_rect: Option<Rect>,
    was_focused: bool,
    session_text: Option<String>,

    escalate: u8,
    escalate_base: usize,

    last_click_ms: Option<u128>,
    last_click_pos: usize,
    click_count: u32,

    alt_drag: Option<usize>,

    /// Color swatches painted next to `#hex` colors in the last
    /// paint: (screen rect, byte range in the text, parsed color).
    swatches: Vec<(Rect, std::ops::Range<usize>, Color)>,

    /// Open color picker for a `#hex` word, if any.
    picker: Option<ColorPickerState>,

    /// Last caret offset reported to `on_caret_change`.
    last_caret_notified: Option<usize>,

    engine: BufferEngine,
}

/// Open color-picker popup for one `#hex` word in the document.
/// Rects are in window coordinates (same space as paint).
#[derive(Clone)]
struct ColorPickerState {
    /// Byte range of the hex word being edited (includes `#`).
    byte_range: std::ops::Range<usize>,
    panel: Rect,
    sv: Rect,
    hue_rect: Rect,
    hue_deg: f32,
    sat: f32,
    val: f32,
}

/// Cloneable handle to a [`TextArea`]'s live state, for integrations
/// that outlive a single frame's view instance (completion popups,
/// formatting actions, …). Obtained from [`TextArea::handle`].
#[derive(Clone)]
pub struct TextAreaHandle {
    state: Rc<RefCell<AreaState>>,
    source: DocSource,
    revision: Signal<u32>,
}

impl TextAreaHandle {
    /// Current main caret char offset.
    #[must_use]
    pub fn caret(&self) -> usize {
        self.state
            .borrow()
            .carets
            .first()
            .copied()
            .unwrap_or_default()
            .offset
    }

    /// Move the caret to `caret` (char offset, clamped).
    pub fn set_caret(&self, caret: usize) {
        {
            let mut s = self.state.borrow_mut();
            self.source.ensure(&mut s.engine);
            let caret = caret.min(s.engine.len_chars());
            s.carets = vec![Caret::collapsed(caret)];
            s.escalate = 0;
            s.escalate_base = caret;
            s.goal_x = None;
        }
        self.revision
            .set(self.revision.get_untracked().wrapping_add(1));
    }

    /// Caret rect from the last paint (window coords), if focused then.
    #[must_use]
    pub fn caret_rect(&self) -> Option<Rect> {
        self.state.borrow().caret_rect
    }

    /// Replace char range `start..end` with `text`; caret lands after
    /// the inserted text. Returns the new caret char offset.
    pub fn replace_range(&self, start: usize, end: usize, text: &str) -> usize {
        let caret = TextArea::replace_range_in_state(&self.state, &self.source, start, end, text);
        self.revision
            .set(self.revision.get_untracked().wrapping_add(1));
        caret
    }

    /// Replace the whole document text (e.g. after formatting).
    /// The caret char offset is clamped into the new text.
    pub fn set_text(&self, text: &str) {
        let caret = self.replace_range(0, usize::MAX, text);
        self.set_caret(caret.min(text.chars().count()));
    }
}

/// Finds `#RGB`/`#RRGGBB` color words in `text`:
/// (byte range including `#`, parsed color).
fn find_hex_colors(text: &str) -> Vec<(std::ops::Range<usize>, Color)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'#');
        if bytes[i] == b'#' && prev_ok {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let digits = &text[i + 1..j];
            let after_ok = j >= bytes.len() || !bytes[j].is_ascii_alphanumeric();
            let color = match digits.len() {
                6 if after_ok => u32::from_str_radix(digits, 16).ok().map(Color::hex),
                3 if after_ok => {
                    let expanded: String = digits.chars().flat_map(|c| [c, c]).collect();
                    u32::from_str_radix(&expanded, 16).ok().map(Color::hex)
                }
                _ => None,
            };
            if let Some(color) = color {
                out.push((i..j, color));
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Opens (or retargets) the picker at `slot` for the swatch at
/// `rect`, clamped inside the widget `bounds`.
fn open_color_picker(
    slot: &mut Option<ColorPickerState>,
    rect: Rect,
    range: std::ops::Range<usize>,
    color: Color,
    bounds: Rect,
) {
    let (hue_deg, sat, val) = rgb_to_hsv(color);
    let panel_w = 232.0;
    let panel_h = 204.0;
    let x = rect.left().clamp(
        bounds.left() + 4.0,
        (bounds.right() - panel_w - 4.0).max(bounds.left() + 4.0),
    );
    let mut y = rect.bottom() + 6.0;
    if y + panel_h > bounds.bottom() - 4.0 {
        y = (rect.top() - panel_h - 6.0).max(bounds.top() + 4.0);
    }
    let panel = Rect::from_xywh(x, y, panel_w, panel_h);
    *slot = Some(ColorPickerState {
        byte_range: range,
        panel,
        sv: Rect::from_xywh(x + 12.0, y + 34.0, panel_w - 24.0, 124.0),
        hue_rect: Rect::from_xywh(x + 12.0, y + 170.0, panel_w - 24.0, 14.0),
        hue_deg,
        sat,
        val,
    });
}

/// Size of a color swatch painted inline before a `#hex` word.
const SWATCH_PX: f32 = 10.0;
/// Gap between a swatch and the following `#hex` word.
const SWATCH_GAP: f32 = 4.0;

/// One `#hex` word within a single visual row, byte ranges relative
/// to the row text, plus char columns.
struct RowHex {
    byte_start: usize,
    byte_end: usize,
    start_col: usize,
    color: Color,
}

fn row_hexes(row_text: &str) -> Vec<RowHex> {
    find_hex_colors(row_text)
        .into_iter()
        .map(|(range, color)| {
            let start_col = row_text[..range.start].chars().count();
            RowHex {
                byte_start: range.start,
                byte_end: range.end,
                start_col,
                color,
            }
        })
        .collect()
}

/// Extra x consumed by swatches inserted before `col` on a row:
/// every hex word starting at or before `col` has a swatch (plus
/// gap) reserved in the layout before it.
fn swatch_shift_before(hexes: &[RowHex], col: usize) -> f32 {
    hexes.iter().filter(|h| h.start_col <= col).count() as f32 * (SWATCH_PX + SWATCH_GAP)
}

fn rgb_to_hsv(color: Color) -> (f32, f32, f32) {
    let (r, g, b) = color.to_rgb8();
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    let s = if max == 0.0 { 0.0 } else { d / max };
    (h, s, max)
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let channel = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u32;
    Color::hex((channel(r) << 16) | (channel(g) << 8) | channel(b))
}

impl Default for AreaState {
    fn default() -> Self {
        Self {
            carets: vec![Caret::default()],
            goal_x: None,
            scroll: Vec2::default(),
            viewport: Size::default(),
            content: Size::default(),
            layout: None,
            preedit: String::new(),
            preedit_cursor: None,
            caret_rect: None,
            was_focused: false,
            session_text: None,
            escalate: 0,
            escalate_base: 0,
            last_click_ms: None,
            last_click_pos: 0,
            click_count: 0,
            alt_drag: None,
            swatches: Vec::new(),
            picker: None,
            last_caret_notified: None,
            engine: BufferEngine::new(),
        }
    }
}

fn merge_byte_ranges(ranges: &[(usize, usize)]) -> (Vec<(usize, usize)>, Vec<usize>) {
    if ranges.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    order.sort_by_key(|&i| (ranges[i].0, ranges[i].1));
    let mut merged: Vec<(usize, usize)> = Vec::new();
    let mut owner = vec![0usize; ranges.len()];
    for i in order {
        let (s, e) = ranges[i];
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
            owner[i] = merged.len() - 1;
            continue;
        }
        owner[i] = merged.len();
        merged.push((s, e));
    }
    (merged, owner)
}

fn map_through_deletes(unions: &[(usize, usize)], x: usize) -> usize {
    let mut sub = 0usize;
    for (s, e) in unions {
        if *e <= x {
            sub += e - s;
        } else {
            break;
        }
    }
    x.saturating_sub(sub)
}

fn dedupe_carets(carets: &mut Vec<Caret>) {
    let mut seen = std::collections::HashSet::new();
    carets.retain(|c| seen.insert(c.offset));
    if carets.is_empty() {
        carets.push(Caret::default());
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum StyleFlag {
    Bold,
    Italic,
    Underline,
    Strike,
}

impl StyleFlag {
    fn get(self, a: &SpanAttr) -> bool {
        match self {
            StyleFlag::Bold => a.bold,
            StyleFlag::Italic => a.italic,
            StyleFlag::Underline => a.underline,
            StyleFlag::Strike => a.strike,
        }
    }

    fn set(self, a: &mut SpanAttr, v: bool) {
        match self {
            StyleFlag::Bold => a.bold = v,
            StyleFlag::Italic => a.italic = v,
            StyleFlag::Underline => a.underline = v,
            StyleFlag::Strike => a.strike = v,
        }
    }
}

fn line_starts(chars: &[char]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, &c) in chars.iter().enumerate() {
        if c == '\n' {
            starts.push(i + 1);
        }
    }
    starts
}

#[cfg(test)]
fn line_len(chars: &[char], starts: &[usize], line: usize) -> usize {
    let start = starts.get(line).copied().unwrap_or(chars.len());
    match starts.get(line + 1) {
        Some(&next) => next.saturating_sub(start + 1),
        None => chars.len().saturating_sub(start),
    }
}

fn line_col_of(chars: &[char], starts: &[usize], caret: usize) -> (usize, usize) {
    let caret = caret.min(chars.len());
    let line = starts.partition_point(|&s| s <= caret).saturating_sub(1);
    let line = line.min(starts.len().saturating_sub(1));
    (line, caret - starts[line])
}

#[cfg(test)]
fn caret_of_line_col(chars: &[char], starts: &[usize], line: usize, col: usize) -> usize {
    let line = line.min(starts.len().saturating_sub(1));
    starts[line] + col.min(line_len(chars, starts, line))
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

/// One visual line: a slice of a hard line after soft wrapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowSpan {
    line: usize,
    start: usize,
    end: usize,
}

#[derive(Clone, Debug)]
struct VisualLayout {
    text: String,
    width: f32,
    size: f32,
    weight: FontWeight,
    wrap: bool,
    mode: WrapMode,
    lines: Vec<String>,
    line_starts: Vec<usize>,
    rows: Vec<RowSpan>,
}

trait LineMeasure {
    fn measure_positions(&mut self, text: &str, size: f32, weight: FontWeight) -> Vec<f32>;
}

impl LineMeasure for EventCtx<'_> {
    fn measure_positions(&mut self, text: &str, size: f32, weight: FontWeight) -> Vec<f32> {
        self.caret_positions(text, size, weight)
    }
}

impl LineMeasure for PaintCtx<'_> {
    fn measure_positions(&mut self, text: &str, size: f32, weight: FontWeight) -> Vec<f32> {
        self.caret_positions(text, size, weight)
    }
}

fn build_layout<M: LineMeasure>(
    m: &mut M,
    text: String,
    width: f32,
    size: f32,
    weight: FontWeight,
    wrap: bool,
    mode: WrapMode,
) -> VisualLayout {
    let lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
    let mut line_starts = Vec::with_capacity(lines.len());
    let mut acc = 0usize;
    for line in &lines {
        line_starts.push(acc);
        acc += line.chars().count() + 1;
    }

    let mut rows: Vec<RowSpan> = Vec::with_capacity(lines.len());
    for (li, line) in lines.iter().enumerate() {
        let line_start = line_starts[li];
        let lchars: Vec<char> = line.chars().collect();
        let count = lchars.len();
        if !wrap || width <= 0.0 || count == 0 {
            rows.push(RowSpan {
                line: li,
                start: line_start,
                end: line_start + count,
            });
            continue;
        }
        let pos = m.measure_positions(line, size, weight);
        let full = pos.get(count).copied().unwrap_or(0.0);
        let x_at = |i: usize| pos.get(i).copied().unwrap_or(full);
        if full <= width {
            rows.push(RowSpan {
                line: li,
                start: line_start,
                end: line_start + count,
            });
            continue;
        }

        let mut row_start = 0usize;
        let mut last_break: Option<usize> = None;
        let mut i = 0usize;
        while i < count {
            let row_w = x_at(i + 1) - x_at(row_start);
            if row_w > width && i > row_start {
                let break_at = match last_break {
                    Some(b) if matches!(mode, WrapMode::Word) && b > row_start => b,
                    _ => i,
                };
                rows.push(RowSpan {
                    line: li,
                    start: line_start + row_start,
                    end: line_start + break_at,
                });
                row_start = if break_at == i {
                    i
                } else {
                    (break_at + 1).min(count)
                };
                last_break = None;
                i = row_start;
                continue;
            }
            if lchars[i] == ' ' {
                last_break = Some(i);
            }
            i += 1;
        }
        if row_start < count {
            rows.push(RowSpan {
                line: li,
                start: line_start + row_start,
                end: line_start + count,
            });
        }
    }
    if rows.is_empty() {
        rows.push(RowSpan {
            line: 0,
            start: 0,
            end: 0,
        });
    }

    VisualLayout {
        text,
        width,
        size,
        weight,
        wrap,
        mode,
        lines,
        line_starts,
        rows,
    }
}

impl VisualLayout {
    fn row_text(&self, row: &RowSpan) -> String {
        let base = self.line_starts[row.line];
        self.lines[row.line]
            .chars()
            .skip(row.start - base)
            .take(row.end - row.start)
            .collect()
    }

    fn row_of(&self, caret: usize) -> usize {
        let mut last = 0usize;
        for (i, row) in self.rows.iter().enumerate() {
            last = i;
            if caret <= row.end {
                return i;
            }
        }
        last
    }
}

fn row_prefix_x<M: LineMeasure>(
    m: &mut M,
    layout: &VisualLayout,
    row: &RowSpan,
    col: usize,
    size: f32,
    weight: FontWeight,
) -> f32 {
    let base = row.start - layout.line_starts[row.line];
    let pos = m.measure_positions(&layout.lines[row.line], size, weight);
    let x0 = pos.get(base).copied().unwrap_or(0.0);
    let x1 = pos
        .get(base + col.min(row.end - row.start))
        .copied()
        .unwrap_or(x0);
    x1 - x0
}

fn leading_indent_len(line: &str) -> usize {
    line.chars().take_while(|&c| c == ' ' || c == '\t').count()
}

fn sanitize_multiline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push('\n');
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

impl TextArea {
    pub fn new(value: Signal<String>) -> Self {
        Self::with_source(DocSource::Plain(value))
    }

    pub fn new_styled(value: Signal<StyledDoc>) -> Self {
        Self::with_source(DocSource::Styled(value))
    }

    fn with_source(source: DocSource) -> Self {
        Self {
            source,
            placeholder: String::new(),
            max_length: None,
            max_lines: None,
            min_lines: DEFAULT_MIN_LINES,
            font_size: None,
            weight: None,
            text_color: None,
            placeholder_color: None,
            background: None,
            border_color: None,
            border_width: None,
            radius: None,
            line_height_factor: None,
            current_line: None,
            highlight_current_line: false,
            pad_x: DEFAULT_PAD_X,
            pad_y: DEFAULT_PAD_Y,
            line_numbers: false,
            gutter_bg: None,
            gutter_color: None,
            indent: DEFAULT_INDENT.to_owned(),
            auto_indent: true,
            editable: true,
            soft_wrap: false,
            wrap_mode: WrapMode::Word,
            disabled: false,
            error: false,
            autofocus: false,
            accept_tab: true,
            appearance: None,
            style: LayoutStyle {
                width: Length::Fill(1.0),
                height: Length::Fill(1.0),
                ..LayoutStyle::default()
            },
            margin: Edges::ZERO,
            revision: Signal::new(0),
            state: Rc::new(RefCell::new(AreaState::default())),
            on_edit_start: None,
            on_edit_end: None,
            on_scroll: None,
            on_caret_change: None,
            on_hover_offset: None,
            on_key_preview: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Requests keyboard focus as soon as the area mounts.
    pub fn autofocus(mut self, on: bool) -> Self {
        self.autofocus = on;
        self
    }

    pub fn max_length(mut self, max: usize) -> Self {
        self.max_length = Some(max);
        self
    }

    pub fn max_lines(mut self, max: usize) -> Self {
        self.max_lines = Some(max.max(1));
        self
    }

    pub fn min_lines(mut self, min: usize) -> Self {
        self.min_lines = min.max(1);
        self
    }

    pub fn on_edit_start(mut self, f: impl Fn() + 'static) -> Self {
        self.on_edit_start = Some(Rc::new(f));
        self
    }

    pub fn on_edit_end(mut self, f: impl Fn(String) + 'static) -> Self {
        self.on_edit_end = Some(Rc::new(f));
        self
    }

    pub fn on_scroll(mut self, f: impl Fn(Vec2) + 'static) -> Self {
        self.on_scroll = Some(Rc::new(f));
        self
    }

    /// See the field docs: fires when the main caret char offset
    /// changes (detected during paint, so also for mouse-driven moves).
    pub fn on_caret_change(mut self, f: impl Fn(&TextArea, usize) + 'static) -> Self {
        self.on_caret_change = Some(Rc::new(f));
        self
    }

    /// Fired on pointer move with the char offset under the pointer.
    pub fn on_hover_offset(mut self, f: impl Fn(Option<usize>) + 'static) -> Self {
        self.on_hover_offset = Some(Rc::new(f));
        self
    }

    /// Inspect keys before built-in handling; return `true` to consume.
    pub fn on_key_preview(mut self, f: impl Fn(&TextArea, &KeyEvent) -> bool + 'static) -> Self {
        self.on_key_preview = Some(Rc::new(f));
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn weight(mut self, weight: FontWeight) -> Self {
        self.weight = Some(weight);
        self
    }

    pub fn bold(mut self, bold: bool) -> Self {
        self.weight = Some(if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        });
        self
    }

    pub fn color(mut self, color: Color) -> Self {
        self.text_color = Some(color);
        self
    }

    pub fn placeholder_color(mut self, color: Color) -> Self {
        self.placeholder_color = Some(color);
        self
    }

    pub fn background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    pub fn border_color(mut self, color: Color) -> Self {
        self.border_color = Some(color);
        self
    }

    pub fn border_width(mut self, width: f32) -> Self {
        self.border_width = Some(width.max(0.0));
        self
    }

    pub fn border(mut self, width: f32, color: Color) -> Self {
        self.border_width = Some(width.max(0.0));
        self.border_color = Some(color);
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(radius.max(0.0));
        self
    }

    pub fn line_height_factor(mut self, factor: f32) -> Self {
        self.line_height_factor = Some(factor);
        self
    }

    pub fn current_line(mut self, color: Color) -> Self {
        self.current_line = Some(color);
        self.highlight_current_line = true;
        self
    }

    pub fn highlight_current_line(mut self, on: bool) -> Self {
        self.highlight_current_line = on;
        self
    }

    pub fn padding(mut self, padding: impl Into<Edges>) -> Self {
        let p = padding.into();
        self.pad_x = (p.left + p.right) * 0.5;
        self.pad_y = (p.top + p.bottom) * 0.5;
        self
    }

    pub fn padding_xy(mut self, x: f32, y: f32) -> Self {
        self.pad_x = x.max(0.0);
        self.pad_y = y.max(0.0);
        self
    }

    pub fn line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    pub fn gutter_bg(mut self, color: Color) -> Self {
        self.gutter_bg = Some(color);
        self
    }

    pub fn gutter_color(mut self, color: Color) -> Self {
        self.gutter_color = Some(color);
        self
    }

    pub fn indent(mut self, indent: impl Into<String>) -> Self {
        self.indent = indent.into();
        self
    }

    pub fn auto_indent(mut self, on: bool) -> Self {
        self.auto_indent = on;
        self
    }

    pub fn editable(mut self, editable: bool) -> Self {
        self.editable = editable;
        self
    }

    /// Keeps the area focusable and selectable while blocking edits.
    pub fn readonly(mut self, readonly: bool) -> Self {
        self.editable = !readonly;
        self
    }

    /// Soft-wraps long lines at the current width.
    pub fn soft_wrap(mut self, on: bool) -> Self {
        self.soft_wrap = on;
        self
    }

    pub fn wrap_mode(mut self, mode: WrapMode) -> Self {
        self.wrap_mode = mode;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Draws the error border. The message itself belongs to the form field.
    pub fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    /// Grows the area with its content instead of filling the parent.
    pub fn auto_size(mut self, auto: bool) -> Self {
        self.style.height = if auto { Length::Fit } else { Length::Fill(1.0) };
        self
    }

    pub fn accept_tab(mut self, on: bool) -> Self {
        self.accept_tab = on;
        self
    }

    pub fn appearance(mut self, style: TextAreaStyle) -> Self {
        self.appearance = Some(style);
        self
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

    pub fn margin(mut self, margin: impl Into<Edges>) -> Self {
        let m = margin.into();
        self.margin = Edges::only(
            sanitize_margin(m.left),
            sanitize_margin(m.top),
            sanitize_margin(m.right),
            sanitize_margin(m.bottom),
        );
        self
    }

    pub fn margin_xy(self, x: f32, y: f32) -> Self {
        self.margin(Edges::xy(x, y))
    }

    pub fn margin_x(mut self, x: f32) -> Self {
        let x = sanitize_margin(x);
        self.margin.left = x;
        self.margin.right = x;
        self
    }

    pub fn margin_y(mut self, y: f32) -> Self {
        let y = sanitize_margin(y);
        self.margin.top = y;
        self.margin.bottom = y;
        self
    }

    pub fn margin_left(mut self, v: f32) -> Self {
        self.margin.left = sanitize_margin(v);
        self
    }

    pub fn margin_right(mut self, v: f32) -> Self {
        self.margin.right = sanitize_margin(v);
        self
    }

    pub fn margin_top(mut self, v: f32) -> Self {
        self.margin.top = sanitize_margin(v);
        self
    }

    pub fn margin_bottom(mut self, v: f32) -> Self {
        self.margin.bottom = sanitize_margin(v);
        self
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut AreaState) -> R) -> R {
        f(&mut self.state.borrow_mut())
    }

    fn main_mut(s: &mut AreaState) -> &mut Caret {
        if s.carets.is_empty() {
            s.carets.push(Caret::default());
        }
        &mut s.carets[0]
    }

    fn main_of(s: &AreaState) -> Caret {
        s.carets.first().copied().unwrap_or_default()
    }

    fn reset_escalate(s: &mut AreaState) {
        s.escalate = 0;
        s.escalate_base = 0;
    }

    fn chars_via(source: &DocSource) -> Vec<char> {
        source.get_text().chars().collect()
    }

    fn chars(&self) -> Vec<char> {
        Self::chars_via(&self.source)
    }

    fn layout_for<M: LineMeasure>(
        &self,
        m: &mut M,
        width: f32,
        size: f32,
        weight: FontWeight,
    ) -> Rc<VisualLayout> {
        let text = self.source.get_text();
        if let Some(layout) = self.with_state(|s| s.layout.clone())
            && layout.text == text
            && (layout.width - width).abs() < 0.5
            && (layout.size - size).abs() < 0.01
            && layout.weight == weight
            && layout.wrap == self.soft_wrap
            && layout.mode == self.wrap_mode
        {
            return layout;
        }
        let layout = Rc::new(build_layout(
            m,
            text,
            width.max(0.0),
            size,
            weight,
            self.soft_wrap,
            self.wrap_mode,
        ));
        self.with_state(|s| s.layout = Some(layout.clone()));
        layout
    }

    fn gutter_w(&self, size: f32) -> f32 {
        if !self.line_numbers {
            return 0.0;
        }
        let lines = self.source.get_text().lines().count().max(1);
        let digits = lines.to_string().len().max(2) as f32;
        digits * size * 0.62 + 16.0
    }

    fn event_layout(&self, ctx: &mut EventCtx) -> Rc<VisualLayout> {
        let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
        let size = self.resolved_font_size(&theme);
        let weight = self.font_weight();
        let width = (ctx.rect.size.width - self.pad_x * 2.0 - self.gutter_w(size)).max(0.0);
        self.layout_for(ctx, width, size, weight)
    }

    fn starts(&self, chars: &[char]) -> Vec<usize> {
        line_starts(chars)
    }

    pub fn caret(&self) -> usize {
        self.with_state(|s| Self::main_of(s).offset)
    }

    pub fn caret_count(&self) -> usize {
        self.with_state(|s| s.carets.len().max(1))
    }

    pub fn set_caret(&self, caret: usize) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let caret = caret.min(s.engine.len_chars());
            s.carets = vec![Caret::collapsed(caret)];
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
        self.notify_caret_change();
    }

    /// A cloneable handle to this area's live state. Views in sequoia
    /// are rebuilt every frame, so integrations (completion popups,
    /// toolbars) keep a handle from `on_caret_change` /
    /// `on_key_preview` and mutate through it between frames.
    #[must_use]
    pub fn handle(&self) -> TextAreaHandle {
        TextAreaHandle {
            state: self.state.clone(),
            source: self.source.clone(),
            revision: self.revision.clone(),
        }
    }

    /// Screen-space rect of the caret from the last paint, if the area
    /// was focused then. Anchor popups under the caret with this.
    #[must_use]
    pub fn caret_rect(&self) -> Option<Rect> {
        self.with_state(|s| s.caret_rect)
    }

    /// Replace the char range `start..end` with `text`, commit to the
    /// bound document signal, and place the caret right after the
    /// inserted text. Returns the new caret char offset. One undo step.
    pub fn replace_range(&self, start: usize, end: usize, text: &str) -> usize {
        let caret = Self::replace_range_in_state(&self.state, &self.source, start, end, text);
        self.bump();
        caret
    }

    fn replace_range_in_state(
        state: &Rc<RefCell<AreaState>>,
        source: &DocSource,
        start: usize,
        end: usize,
        text: &str,
    ) -> usize {
        let mut s = state.borrow_mut();
        source.ensure(&mut s.engine);
        let len = s.engine.len_chars();
        let a = start.min(len);
        let b = end.min(len).max(a);
        let byte_a = s.engine.to_bytes(a);
        let byte_b = s.engine.to_bytes(b);
        if byte_a < byte_b {
            s.engine.delete(byte_a..byte_b);
        }
        if !text.is_empty() {
            s.engine.insert(byte_a, text);
        }
        source.commit(&mut s.engine);
        let caret = (a + text.chars().count()).min(s.engine.len_chars());
        s.carets = vec![Caret::collapsed(caret)];
        s.escalate = 0;
        s.escalate_base = caret;
        s.goal_x = None;
        caret
    }

    fn notify_caret_change(&self) {
        let caret = self.caret();
        let changed = self.with_state(|s| {
            if s.last_caret_notified == Some(caret) {
                false
            } else {
                s.last_caret_notified = Some(caret);
                true
            }
        });
        if changed && let Some(f) = &self.on_caret_change {
            f(self, caret);
        }
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        self.with_state(|s| {
            let m = Self::main_of(s);
            m.anchor.map(|a| (a.min(m.offset), a.max(m.offset)))
        })
    }

    pub fn selections(&self) -> Vec<(usize, usize)> {
        self.with_state(|s| s.carets.iter().filter_map(|c| c.selected()).collect())
    }

    pub fn caret_line_col(&self) -> (usize, usize) {
        let chars = self.chars();
        let starts = self.starts(&chars);
        let caret = self.caret();
        line_col_of(&chars, &starts, caret)
    }

    pub fn line_count(&self) -> usize {
        let chars = self.chars();
        self.starts(&chars).len()
    }

    pub fn scroll_offset(&self) -> Vec2 {
        self.with_state(|s| s.scroll)
    }

    pub fn scroll_to(&self, offset: Vec2) {
        let (viewport, content) = self.with_state(|s| (s.viewport, s.content));
        let next = clamp_scroll(offset, content.width, content.height, viewport, self.pad());
        let changed = self.with_state(|s| {
            if s.scroll != next {
                s.scroll = next;
                true
            } else {
                false
            }
        });
        if changed {
            if let Some(f) = &self.on_scroll {
                f(next);
            }
            self.bump();
        }
    }

    fn pad(&self) -> (f32, f32) {
        (self.pad_x, self.pad_y)
    }

    fn begin_session(&self) {
        let cur = self.source.get_text();
        self.with_state(|s| {
            s.session_text = Some(cur);
            s.was_focused = true;
        });
        if let Some(f) = &self.on_edit_start {
            f();
        }
    }

    fn note_focus(&self, focused: bool) {
        enum Trans {
            Start,
            End(String),
            None,
        }
        let cur = self.source.get_text();
        let trans = self.with_state(|s| {
            let was = s.was_focused;
            s.was_focused = focused;
            if !was && focused {
                s.session_text = Some(cur.clone());
                Trans::Start
            } else if was && !focused {
                // Losing focus dismisses the color picker (clicks
                // outside the widget never reach its event handler).
                s.picker = None;
                match s.session_text.take() {
                    Some(before) if before != cur => Trans::End(cur.clone()),
                    _ => Trans::None,
                }
            } else {
                Trans::None
            }
        });
        match trans {
            Trans::Start => {
                if let Some(f) = &self.on_edit_start {
                    f();
                }
            }
            Trans::End(text) => {
                if let Some(f) = &self.on_edit_end {
                    f(text);
                }
            }
            Trans::None => {}
        }
    }

    fn set_caret_extend(&self, caret: usize, extend: bool) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let caret = caret.min(s.engine.len_chars());
            let main = Self::main_of(s);
            s.carets = vec![main];
            Self::main_mut(s).move_to(caret, extend);
            Self::reset_escalate(s);
            s.goal_x = None;
        });
    }

    fn bump(&self) {
        self.revision
            .set(self.revision.get_untracked().wrapping_add(1));
    }

    fn font_weight(&self) -> FontWeight {
        self.weight
            .or_else(|| {
                self.appearance
                    .and_then(|s| s.font_weight)
                    .map(FontWeight::new)
            })
            .unwrap_or_default()
    }

    fn resolved_font_size(&self, theme: &Theme) -> f32 {
        self.font_size
            .or_else(|| self.appearance.and_then(|s| s.font_size))
            .unwrap_or(theme.font_size)
    }

    fn line_height(&self) -> f32 {
        let size = self
            .font_size
            .or_else(|| self.appearance.and_then(|s| s.font_size))
            .unwrap_or(14.0);
        size * self
            .line_height_factor
            .or_else(|| self.appearance.and_then(|s| s.line_height))
            .unwrap_or(DEFAULT_LINE_HEIGHT)
            .clamp(1.0, 3.0)
    }

    fn resolved_line_height(&self, theme: &Theme) -> f32 {
        self.resolved_font_size(theme)
            * self
                .line_height_factor
                .or_else(|| self.appearance.and_then(|s| s.line_height))
                .unwrap_or(DEFAULT_LINE_HEIGHT)
                .clamp(1.0, 3.0)
    }

    fn resolved_text_color(&self, theme: &Theme) -> Color {
        self.text_color
            .or_else(|| self.appearance.and_then(|s| s.text))
            .unwrap_or(theme.text)
    }

    fn resolved_placeholder_color(&self, theme: &Theme) -> Color {
        self.placeholder_color
            .or_else(|| self.appearance.and_then(|s| s.placeholder))
            .unwrap_or(theme.text_secondary)
    }

    fn resolved_background(&self, theme: &Theme) -> Color {
        self.background
            .or_else(|| self.appearance.and_then(|s| s.background))
            .unwrap_or(theme.surface)
    }

    fn resolved_border(&self, theme: &Theme) -> Option<(f32, Color)> {
        let width = self
            .border_width
            .or_else(|| self.appearance.and_then(|s| s.border_width))
            .unwrap_or(1.0)
            .max(0.0);
        if width <= 0.0 {
            return None;
        }
        let color = self
            .border_color
            .or_else(|| self.appearance.and_then(|s| s.border))
            .unwrap_or(theme.border);
        if color.a <= 0.0 {
            return None;
        }
        Some((width, color))
    }

    fn resolved_radius(&self, theme: &Theme) -> f32 {
        self.radius
            .or_else(|| self.appearance.and_then(|s| s.radius))
            .unwrap_or(theme.radius)
            .max(0.0)
    }

    fn delete_selection(&self) -> bool {
        let source = self.source.clone();
        let mut deleted = false;
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();

            if s.carets.len() <= 1 {
                let m = Self::main_of(s);
                let Some((mut a, mut b)) = m.anchor.map(|x| (x.min(m.offset), x.max(m.offset)))
                else {
                    return;
                };
                if a == b {
                    Self::main_mut(s).anchor = None;
                    return;
                }
                (a, b) = (a.min(len), b.min(len));
                let (ab, bb) = (s.engine.to_bytes(a), s.engine.to_bytes(b));
                s.engine.delete(ab..bb);
                source.commit(&mut s.engine);
                let offset = s.engine.to_chars(ab);
                let main = Self::main_mut(s);
                main.offset = offset;
                main.anchor = None;
                s.goal_x = None;
                Self::reset_escalate(s);
                deleted = true;
                return;
            }

            let mut pre: Vec<(usize, usize, usize)> = Vec::new();
            for (i, c) in s.carets.iter().enumerate() {
                if let Some((a, b)) = c.selected() {
                    let (a, b) = (a.min(len), b.min(len));
                    if a < b {
                        pre.push((i, s.engine.to_bytes(a), s.engine.to_bytes(b)));
                    }
                } else if c.anchor.is_some() {
                }
            }
            for c in s.carets.iter_mut() {
                if c.selected().is_none() {
                    c.anchor = None;
                }
            }
            if pre.is_empty() {
                return;
            }
            let raw: Vec<(usize, usize)> = pre.iter().map(|&(_, a, b)| (a, b)).collect();
            let (merged, owner) = merge_byte_ranges(&raw);
            let ranges: Vec<std::ops::Range<usize>> = merged.iter().map(|&(a, b)| a..b).collect();
            s.engine.delete_many(ranges);
            source.commit(&mut s.engine);
            let new_len = s.engine.len_chars();

            let mut new_offsets = vec![0usize; s.carets.len()];
            let mut touched = vec![false; s.carets.len()];
            for (k, &(i, _, _)) in pre.iter().enumerate() {
                let (us, _) = merged[owner[k]];
                let mapped = map_through_deletes(&merged, us);
                new_offsets[i] = s.engine.to_chars(mapped).min(new_len);
                touched[i] = true;
            }
            for (i, c) in s.carets.iter_mut().enumerate() {
                if touched[i] {
                    c.offset = new_offsets[i];
                    c.anchor = None;
                }
            }

            dedupe_carets(&mut s.carets);
            s.goal_x = None;
            Self::reset_escalate(s);
            deleted = true;
        });
        if deleted {
            self.bump();
        }
        deleted
    }

    pub fn selected_text(&self) -> Option<String> {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let mut parts = Vec::new();
            for c in &s.carets {
                if let Some((a, b)) = c.selected() {
                    let (a, b) = (a.min(len), b.min(len));
                    if a < b {
                        let text = s
                            .engine
                            .buffer()
                            .substring(s.engine.to_bytes(a)..s.engine.to_bytes(b));
                        if !text.is_empty() {
                            parts.push(text);
                        }
                    }
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        })
    }

    pub fn select_range(&self, a: usize, b: usize) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let (a, b) = (a.min(len), b.min(len));

            s.carets = vec![Caret {
                offset: b,
                anchor: if a == b { None } else { Some(a) },
            }];
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    pub fn clear_selection(&self) -> bool {
        let had = self.with_state(|s| {
            let had = s.carets.iter().any(|c| c.anchor.is_some());
            for c in s.carets.iter_mut() {
                c.anchor = None;
            }
            Self::reset_escalate(s);
            had
        });
        if had {
            self.bump();
        }
        had
    }

    pub fn select_all(&self) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            s.carets = vec![Caret {
                offset: len,
                anchor: Some(0),
            }];
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn insert_str(&self, text: &str) {
        if !self.editable || text.is_empty() {
            return;
        }
        let source = self.source.clone();
        let single = self.with_state(|s| s.carets.len() <= 1);
        if single {
            self.with_state(|st| {
                source.ensure(&mut st.engine);
                let total = st.engine.len_chars();

                let sel_bytes = match Self::main_of(st).anchor.map(|a| {
                    (
                        a.min(Self::main_of(st).offset),
                        a.max(Self::main_of(st).offset),
                    )
                }) {
                    None => None,
                    Some((a, b)) if a == b => {
                        Self::main_mut(st).anchor = None;
                        None
                    }
                    Some((a, b)) => {
                        let (a, b) = (a.min(total), b.min(total));
                        Some((st.engine.to_bytes(a), st.engine.to_bytes(b)))
                    }
                };

                let allowed = match self.max_length {
                    Some(max) => max.saturating_sub(total),
                    None => usize::MAX,
                };
                let ins = BufferEngine::fit_prefix(text, allowed);
                let caret_b = match sel_bytes {
                    Some((ab, bb)) => {
                        st.engine.replace(ab..bb, ins);
                        ab + ins.len()
                    }
                    None => {
                        let caret_b = st.engine.to_bytes(Self::main_of(st).offset.min(total));
                        st.engine.insert(caret_b, ins);
                        caret_b + ins.len()
                    }
                };
                if let Some(max) = self.max_lines {
                    st.engine.enforce_max_lines(max);
                }
                source.commit(&mut st.engine);

                let offset = st.engine.to_chars(caret_b).min(st.engine.len_chars());
                let main = Self::main_mut(st);
                main.offset = offset;
                main.anchor = None;
                st.goal_x = None;
                Self::reset_escalate(st);
            });
            self.bump();
            return;
        }

        self.with_state(|st| {
            source.ensure(&mut st.engine);
            let total = st.engine.len_chars();
            let mut sel_pre: Vec<(usize, usize, usize)> = Vec::new();
            for (i, c) in st.carets.iter().enumerate() {
                if let Some((a, b)) = c.selected() {
                    let (a, b) = (a.min(total), b.min(total));
                    if a < b {
                        sel_pre.push((i, st.engine.to_bytes(a), st.engine.to_bytes(b)));
                    }
                }
            }
            let raw: Vec<(usize, usize)> = sel_pre.iter().map(|&(_, a, b)| (a, b)).collect();
            let (merged, owner) = merge_byte_ranges(&raw);
            if !merged.is_empty() {
                let ranges: Vec<std::ops::Range<usize>> =
                    merged.iter().map(|&(a, b)| a..b).collect();
                st.engine.delete_many(ranges);
            }

            let mut points: Vec<usize> = Vec::with_capacity(st.carets.len());
            let mut caret_union: Vec<Option<usize>> = vec![None; st.carets.len()];
            for (k, &(i, _, _)) in sel_pre.iter().enumerate() {
                caret_union[i] = Some(owner[k]);
            }
            for (i, c) in st.carets.iter().enumerate() {
                let pre_b = match caret_union[i] {
                    Some(u) => merged[u].0,
                    None => st.engine.to_bytes(c.offset.min(total)),
                };

                let mut u_hit = caret_union[i];
                if u_hit.is_none() {
                    for (u, &(us, ue)) in merged.iter().enumerate() {
                        if pre_b >= us && pre_b < ue {
                            u_hit = Some(u);
                            break;
                        }
                    }
                }
                let post_b = match u_hit {
                    Some(u) => map_through_deletes(&merged, merged[u].0),
                    None => map_through_deletes(&merged, pre_b),
                };
                points.push(post_b);
            }

            let allowed = match self.max_length {
                Some(max) => max.saturating_sub(total),
                None => usize::MAX,
            };
            let ins = BufferEngine::fit_prefix(text, allowed);
            if ins.is_empty() {
                source.commit(&mut st.engine);
                let new_len = st.engine.len_chars();
                for (i, c) in st.carets.iter_mut().enumerate() {
                    c.offset = st.engine.to_chars(points[i]).min(new_len);
                    c.anchor = None;
                }
                dedupe_carets(&mut st.carets);
                st.goal_x = None;
                Self::reset_escalate(st);
                return;
            }

            let mut uniq = points.clone();
            uniq.sort_unstable();
            uniq.dedup();

            let mut pcs: Vec<usize> = uniq.iter().map(|&p| st.engine.to_chars(p)).collect();
            pcs.sort_unstable();
            let ins_chars = ins.chars().count();
            let at: Vec<usize> = uniq.clone();
            st.engine.insert_at_many(at, ins);
            if let Some(max) = self.max_lines {
                st.engine.enforce_max_lines(max);
            }
            source.commit(&mut st.engine);
            let new_len = st.engine.len_chars();

            let mut new_offsets = vec![0usize; st.carets.len()];
            for (i, &p) in points.iter().enumerate() {
                let pc = st.engine.to_chars(p);
                let below = pcs.iter().filter(|&&q| q < pc).count();
                new_offsets[i] = (pc + ins_chars * (1 + below)).min(new_len);
            }
            for (i, c) in st.carets.iter_mut().enumerate() {
                c.offset = new_offsets[i];
                c.anchor = None;
            }
            dedupe_carets(&mut st.carets);
            st.goal_x = None;
            Self::reset_escalate(st);
        });
        self.bump();
    }

    fn delete_range_for(
        engine: &BufferEngine,
        caret_b: usize,
        back: bool,
        word: bool,
    ) -> (usize, usize) {
        let buf = engine.buffer();
        if back {
            let from_b = if word {
                sequoia_buffer::word_start_before(buf, caret_b)
            } else {
                sequoia_buffer::prev_grapheme(buf, caret_b)
            };
            (from_b, caret_b)
        } else {
            let to_b = if word {
                sequoia_buffer::word_end_after(buf, caret_b)
            } else {
                sequoia_buffer::next_grapheme(buf, caret_b)
            };
            (caret_b, to_b)
        }
    }

    fn backspace(&self, word: bool) {
        // Backspace always deletes the character before the caret.
        // (It used to first strip styling from a styled character at
        // a span boundary, which made deleting highlighted code take
        // several presses per character.)
        if !self.editable {
            return;
        }
        if self.delete_selection() {
            return;
        }
        let source = self.source.clone();

        if self.with_state(|s| s.carets.len() <= 1) {
            self.with_state(|s| {
                source.ensure(&mut s.engine);
                let len = s.engine.len_chars();
                let caret = Self::main_of(s).offset.min(len);
                if caret == 0 {
                    return;
                }
                let caret_b = s.engine.to_bytes(caret);
                let (from_b, _) = Self::delete_range_for(&s.engine, caret_b, true, word);
                s.engine.delete(from_b..caret_b);
                source.commit(&mut s.engine);
                let offset = s.engine.to_chars(from_b);
                let main = Self::main_mut(s);
                main.offset = offset;
                main.anchor = None;
                s.goal_x = None;
                Self::reset_escalate(s);
            });
            self.bump();
            return;
        }

        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();

            let pre_bytes: Vec<usize> = s
                .carets
                .iter()
                .map(|c| s.engine.to_bytes(c.offset.min(len)))
                .collect();

            let mut ranges: Vec<(usize, usize)> = Vec::new();
            let mut owners: Vec<usize> = Vec::new();
            for (i, c) in s.carets.iter().enumerate() {
                let caret = c.offset.min(len);
                let caret_b = s.engine.to_bytes(caret);
                if caret == 0 {
                    continue;
                }
                let (from_b, to_b) = Self::delete_range_for(&s.engine, caret_b, true, word);
                if from_b < to_b {
                    ranges.push((from_b, to_b));
                    owners.push(i);
                }
            }
            if ranges.is_empty() {
                let new_len = s.engine.len_chars();
                for c in s.carets.iter_mut() {
                    c.offset = c.offset.min(new_len);
                    c.anchor = None;
                }
                Self::reset_escalate(s);
                return;
            }
            let raw = ranges.clone();
            let (merged, owner) = merge_byte_ranges(&raw);
            let dranges: Vec<std::ops::Range<usize>> = merged.iter().map(|&(a, b)| a..b).collect();
            s.engine.delete_many(dranges);
            source.commit(&mut s.engine);
            let new_len = s.engine.len_chars();

            let mut new_offsets = vec![0usize; s.carets.len()];
            let mut touched = vec![false; s.carets.len()];
            for (k, &i) in owners.iter().enumerate() {
                let (us, _) = merged[owner[k]];
                new_offsets[i] = s
                    .engine
                    .to_chars(map_through_deletes(&merged, us))
                    .min(new_len);
                touched[i] = true;
            }
            for (i, c) in s.carets.iter_mut().enumerate() {
                if !touched[i] {
                    let pb = pre_bytes[i];
                    c.offset = s
                        .engine
                        .to_chars(map_through_deletes(&merged, pb))
                        .min(new_len);
                } else {
                    c.offset = new_offsets[i];
                }
                c.anchor = None;
            }
            s.goal_x = None;
            Self::reset_escalate(s);
            dedupe_carets(&mut s.carets);
        });
        self.bump();
    }

    fn delete(&self, word: bool) {
        if !self.editable {
            return;
        }
        if self.delete_selection() {
            return;
        }
        let source = self.source.clone();
        if self.with_state(|s| s.carets.len() <= 1) {
            self.with_state(|s| {
                source.ensure(&mut s.engine);
                let len = s.engine.len_chars();
                let caret = Self::main_of(s).offset.min(len);
                if caret >= len {
                    return;
                }
                let caret_b = s.engine.to_bytes(caret);
                let (_, to_b) = Self::delete_range_for(&s.engine, caret_b, false, word);
                s.engine.delete(caret_b..to_b);
                source.commit(&mut s.engine);
                let offset = s.engine.to_chars(caret_b);
                let main = Self::main_mut(s);
                main.offset = offset;
                main.anchor = None;
                s.goal_x = None;
                Self::reset_escalate(s);
            });
            self.bump();
            return;
        }

        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let pre_bytes: Vec<usize> = s
                .carets
                .iter()
                .map(|c| s.engine.to_bytes(c.offset.min(len)))
                .collect();
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            let mut owners: Vec<usize> = Vec::new();
            for (i, &cb) in pre_bytes.iter().enumerate() {
                let caret = s.carets[i].offset.min(len);
                if caret >= len {
                    continue;
                }
                let (_, to_b) = Self::delete_range_for(&s.engine, cb, false, word);
                if cb < to_b {
                    ranges.push((cb, to_b));
                    owners.push(i);
                }
            }
            if ranges.is_empty() {
                Self::reset_escalate(s);
                return;
            }
            let (merged, owner) = merge_byte_ranges(&ranges);
            let dranges: Vec<std::ops::Range<usize>> = merged.iter().map(|&(a, b)| a..b).collect();
            s.engine.delete_many(dranges);
            source.commit(&mut s.engine);
            let new_len = s.engine.len_chars();
            let mut new_offsets = vec![0usize; s.carets.len()];
            let mut touched = vec![false; s.carets.len()];
            for (k, &i) in owners.iter().enumerate() {
                let (us, _) = merged[owner[k]];
                new_offsets[i] = s
                    .engine
                    .to_chars(map_through_deletes(&merged, us))
                    .min(new_len);
                touched[i] = true;
            }
            for (i, c) in s.carets.iter_mut().enumerate() {
                if touched[i] {
                    c.offset = new_offsets[i];
                } else {
                    c.offset = s
                        .engine
                        .to_chars(map_through_deletes(&merged, pre_bytes[i]))
                        .min(new_len);
                }
                c.anchor = None;
            }
            s.goal_x = None;
            Self::reset_escalate(s);
            dedupe_carets(&mut s.carets);
        });
        self.bump();
    }

    fn move_caret(&self, delta: isize, extend: bool) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            for c in s.carets.iter_mut() {
                let mut caret_b = s.engine.to_bytes(c.offset.min(len));
                let steps = delta.unsigned_abs().max(1);
                for _ in 0..steps {
                    let b = if delta < 0 {
                        sequoia_buffer::prev_grapheme(s.engine.buffer(), caret_b)
                    } else {
                        sequoia_buffer::next_grapheme(s.engine.buffer(), caret_b)
                    };
                    if b == caret_b {
                        break;
                    }
                    caret_b = b;
                }
                c.move_to(s.engine.to_chars(caret_b), extend);
            }
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn move_word(&self, dir: isize, extend: bool) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            for c in s.carets.iter_mut() {
                let caret_b = s.engine.to_bytes(c.offset.min(len));
                let next_b = if dir < 0 {
                    sequoia_buffer::word_start_before(s.engine.buffer(), caret_b)
                } else {
                    sequoia_buffer::word_end_after(s.engine.buffer(), caret_b)
                };
                c.move_to(s.engine.to_chars(next_b), extend);
            }
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn move_home(&self, extend: bool, doc: bool, ctx: &mut EventCtx) {
        let layout = self.event_layout(ctx);
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            for c in s.carets.iter_mut() {
                let next = if doc {
                    0
                } else {
                    let ri = layout.row_of(c.offset.min(len));
                    layout.rows.get(ri).map(|r| r.start).unwrap_or(0)
                };
                c.move_to(next, extend);
            }
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn move_end(&self, extend: bool, doc: bool, ctx: &mut EventCtx) {
        let layout = self.event_layout(ctx);
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let total = s.engine.len_chars();
            for c in s.carets.iter_mut() {
                let next = if doc {
                    total
                } else {
                    let ri = layout.row_of(c.offset.min(total));
                    layout.rows.get(ri).map(|r| r.end).unwrap_or(total)
                };
                c.move_to(next, extend);
            }
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn row_at_y(line_h: f32, rows: usize, cy: f32) -> usize {
        if line_h <= 0.0 || rows == 0 {
            return 0;
        }
        ((cy / line_h).floor() as isize).clamp(0, rows.saturating_sub(1) as isize) as usize
    }

    fn move_visual(&self, dir: isize, steps: usize, extend: bool, ctx: &mut EventCtx) {
        let layout = self.event_layout(ctx);
        let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
        let size = self.resolved_font_size(&theme);
        let weight = self.font_weight();
        let total = layout.rows.last().map(|r| r.end).unwrap_or(0);
        let mains: Vec<usize> =
            self.with_state(|s| s.carets.iter().map(|c| c.offset.min(total)).collect());
        let main_goal = self.with_state(|s| s.goal_x);
        let mut main_goal_next = main_goal;
        let mut nexts: Vec<Option<usize>> = Vec::with_capacity(mains.len());
        let last = layout.rows.len().saturating_sub(1);
        for (idx, caret) in mains.iter().enumerate() {
            let ri = layout.row_of(*caret);
            let target = if dir < 0 {
                ri.saturating_sub(steps)
            } else {
                (ri + steps).min(last)
            };
            if target == ri || layout.rows.is_empty() {
                nexts.push(None);
                continue;
            }
            let current = layout.rows[ri];
            let col = caret
                .saturating_sub(current.start)
                .min(current.end - current.start);
            let caret_x = row_prefix_x(ctx, &layout, &current, col, size, weight);
            let goal = if idx == 0 {
                match main_goal {
                    Some(g) => g,
                    None => {
                        main_goal_next = Some(caret_x);
                        caret_x
                    }
                }
            } else {
                caret_x
            };
            let target_row = layout.rows[target];
            let text = layout.row_text(&target_row);
            let target_col = ctx
                .char_index_from_x(&text, size, weight, goal)
                .min(target_row.end - target_row.start);
            nexts.push(Some(target_row.start + target_col));
        }
        if nexts.iter().all(|n| n.is_none()) {
            if mains.len() == 1 && !extend {
                self.with_state(|s| s.goal_x = None);
            }
            return;
        }
        self.with_state(|s| {
            for (c, next) in s.carets.iter_mut().zip(nexts.iter()) {
                if let Some(next) = next {
                    c.move_to(*next, extend);
                }
            }
            s.goal_x = main_goal_next;
            Self::reset_escalate(s);
        });
    }

    fn move_page(
        &self,
        dir: isize,
        extend: bool,
        viewport_h: f32,
        line_h: f32,
        ctx: &mut EventCtx,
    ) {
        let step = if viewport_h <= 0.0 || line_h <= 0.0 {
            1
        } else {
            ((viewport_h / line_h).floor() as usize).max(1)
        };
        self.move_visual(dir, step, extend, ctx);
        self.with_state(|s| {
            let max_y = (s.content.height + self.pad_y * 2.0 - viewport_h).max(0.0);
            s.scroll.y = (s.scroll.y + dir as f32 * viewport_h).clamp(0.0, max_y);
        });
        self.bump();
    }

    fn on_enter(&self) {
        if !self.editable {
            return;
        }
        if self.with_state(|s| s.carets.len() <= 1) {
            self.delete_selection();
            let source = self.source.clone();
            let indent = self.with_state(|s| {
                source.ensure(&mut s.engine);
                if !self.auto_indent {
                    return String::new();
                }
                let caret_b = s
                    .engine
                    .to_bytes(Self::main_of(s).offset.min(s.engine.len_chars()));
                let lines = s.engine.buffer().lines();
                let (ls, le) = lines.line_range(lines.line_of(caret_b));
                let line_text = s.engine.buffer().substring(ls..le);
                line_text
                    .chars()
                    .take(leading_indent_len(&line_text))
                    .collect()
            });
            self.insert_str(&format!("\n{indent}"));
            return;
        }

        self.delete_selection();
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let total = s.engine.len_chars();
            let mut items: Vec<(usize, String)> = Vec::with_capacity(s.carets.len());
            for c in s.carets.iter() {
                let caret_b = s.engine.to_bytes(c.offset.min(total));
                let indent = if self.auto_indent {
                    let lines = s.engine.buffer().lines();
                    let (ls, le) = lines.line_range(lines.line_of(caret_b));
                    let line_text = s.engine.buffer().substring(ls..le);
                    line_text
                        .chars()
                        .take(leading_indent_len(&line_text))
                        .collect::<String>()
                } else {
                    String::new()
                };
                items.push((caret_b, indent));
            }

            let mut uniq: Vec<usize> = items.iter().map(|(b, _)| *b).collect();
            uniq.sort_unstable();
            uniq.dedup();
            s.engine.insert_at_many(uniq.clone(), "\n");
            if let Some(max) = self.max_lines {
                s.engine.enforce_max_lines(max);
            }

            let post_nl = |pb: usize| -> usize { pb + uniq.iter().filter(|&&q| q <= pb).count() };

            let cur_chars = s.engine.len_chars();
            let indent_total: usize = items.iter().map(|(_, it)| it.chars().count()).sum();
            let allow_indent = match self.max_length {
                Some(max) => cur_chars + indent_total <= max,
                None => true,
            };
            let mut phase2: Vec<(usize, String)> = items
                .iter()
                .map(|(pb, indent)| (post_nl(*pb), indent.clone()))
                .filter(|(_, indent)| !indent.is_empty())
                .collect();
            if !allow_indent {
                phase2.clear();
            }
            phase2.sort_by_key(|b| std::cmp::Reverse(b.0));
            let mut k = 0usize;
            while k < phase2.len() {
                let mut j = k + 1;
                while j < phase2.len() && phase2[j].1 == phase2[k].1 {
                    j += 1;
                }
                let mut pts: Vec<usize> = phase2[k..j].iter().map(|(p, _)| *p).collect();
                pts.sort_unstable();
                pts.dedup();
                let text = phase2[k].1.clone();
                s.engine.insert_at_many(pts, &text);
                k = j;
            }
            if let Some(max) = self.max_lines {
                s.engine.enforce_max_lines(max);
            }
            source.commit(&mut s.engine);

            let new_len = s.engine.len_chars();
            let mut finals: Vec<usize> = Vec::with_capacity(items.len());
            for (pb, indent) in &items {
                let q = post_nl(*pb);
                let own = if allow_indent { indent.len() } else { 0 };
                let below: usize = phase2
                    .iter()
                    .filter(|(p, _)| *p < q)
                    .map(|(_, t)| t.len())
                    .sum();
                finals.push(s.engine.to_chars(q + own + below).min(new_len));
            }
            for (c, f) in s.carets.iter_mut().zip(finals.iter()) {
                c.offset = *f;
                c.anchor = None;
            }
            dedupe_carets(&mut s.carets);
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn on_tab(&self, extend_shift: bool) {
        if !self.editable {
            return;
        }
        if extend_shift {
            self.outdent();
        } else if !self.indent_selection() {
            let indent = self.indent.clone();
            if self.with_state(|s| s.carets.len() <= 1) {
                self.insert_str(&indent);
            } else {
                let source = self.source.clone();
                self.with_state(|s| {
                    source.ensure(&mut s.engine);
                    let total = s.engine.len_chars();
                    let mut pts: Vec<usize> = s
                        .carets
                        .iter()
                        .map(|c| s.engine.to_bytes(c.offset.min(total)))
                        .collect();
                    pts.sort_unstable();
                    pts.dedup();
                    let allowed = match self.max_length {
                        Some(max) => max.saturating_sub(s.engine.len_chars()),
                        None => usize::MAX,
                    };
                    let ins = BufferEngine::fit_prefix(&indent, allowed / s.carets.len().max(1));
                    if ins.is_empty() {
                        return;
                    }

                    let mut pcs: Vec<usize> = pts.iter().map(|&p| s.engine.to_chars(p)).collect();
                    pcs.sort_unstable();
                    let n = ins.chars().count();

                    let pre: Vec<usize> = s.carets.iter().map(|c| c.offset.min(total)).collect();
                    s.engine.insert_at_many(pts, ins);
                    if let Some(max) = self.max_lines {
                        s.engine.enforce_max_lines(max);
                    }
                    source.commit(&mut s.engine);
                    let new_len = s.engine.len_chars();
                    for (c, &old) in s.carets.iter_mut().zip(pre.iter()) {
                        let below = pcs.iter().filter(|&&q| q < old).count();

                        c.offset = (old + n * (1 + below)).min(new_len);
                        c.anchor = None;
                    }
                    dedupe_carets(&mut s.carets);
                    Self::reset_escalate(s);
                    s.goal_x = None;
                });
                self.bump();
            }
        }
    }

    fn indent_selection(&self) -> bool {
        if self.indent.is_empty() {
            return false;
        }
        let source = self.source.clone();
        let indent = self.indent.clone();
        let per = indent.len();

        let take_block = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let buf = s.engine.buffer();
            let lines = buf.lines();
            let total_b = buf.len_bytes();
            let mut touched: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
            let mut any_multi = false;
            for c in s.carets.iter() {
                match c.selected() {
                    Some((a, b)) => {
                        let (a, b) = (a.min(len), b.min(len));
                        if a >= b {
                            continue;
                        }
                        let (ab, bb) = (s.engine.to_bytes(a), s.engine.to_bytes(b));
                        let l0 = lines.line_of(ab);
                        let (mut l1, c1) = lines.line_col(bb.min(total_b));
                        if c1 == 0 && l1 > l0 {
                            l1 -= 1;
                        }
                        if l1 > l0 {
                            any_multi = true;
                        }
                        for l in l0..=l1 {
                            touched.insert(l);
                        }
                    }
                    None => {
                        let cb = s.engine.to_bytes(c.offset.min(len));
                        touched.insert(lines.line_of(cb));
                    }
                }
            }
            if touched.is_empty() {
                return false;
            }

            if s.carets.len() <= 1 && !any_multi {
                return false;
            }
            true
        });
        if !take_block {
            return false;
        }

        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let buf = s.engine.buffer();
            let lines = buf.lines();
            let total_b = buf.len_bytes();
            let len = s.engine.len_chars();

            let mut touched: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
            for c in s.carets.iter() {
                match c.selected() {
                    Some((a, b)) => {
                        let (a, b) = (a.min(len), b.min(len));
                        if a >= b {
                            continue;
                        }
                        let (ab, bb) = (s.engine.to_bytes(a), s.engine.to_bytes(b));
                        let l0 = lines.line_of(ab);
                        let (mut l1, c1) = lines.line_col(bb.min(total_b));
                        if c1 == 0 && l1 > l0 {
                            l1 -= 1;
                        }
                        for l in l0..=l1 {
                            touched.insert(l);
                        }
                    }
                    None => {
                        let cb = s.engine.to_bytes(c.offset.min(len));
                        touched.insert(lines.line_of(cb));
                    }
                }
            }
            let at: Vec<usize> = touched.iter().map(|&l| lines.line_start(l)).collect();
            let shift = |pos: usize| -> usize {
                let mut k = 0usize;
                for &l in touched.iter() {
                    if lines.line_start(l) <= pos {
                        k += 1;
                    } else {
                        break;
                    }
                }
                pos + per * k
            };

            let ends: Vec<(usize, usize)> = s
                .carets
                .iter()
                .map(|c| {
                    let (a, b) = c.ends();
                    let (a, b) = (a.min(len), b.min(len));
                    (shift(s.engine.to_bytes(a)), shift(s.engine.to_bytes(b)))
                })
                .collect();
            s.engine.insert_at_many(at, &indent);
            if let Some(max) = self.max_lines {
                s.engine.enforce_max_lines(max);
            }
            source.commit(&mut s.engine);
            let new_len = s.engine.len_chars();
            for (c, (na, nb)) in s.carets.iter_mut().zip(ends.iter()) {
                let (na, nb) = (
                    s.engine.to_chars(*na).min(new_len),
                    s.engine.to_chars(*nb).min(new_len),
                );

                let was_fwd = c.offset >= c.anchor.unwrap_or(c.offset);
                if na == nb {
                    c.offset = na;
                    c.anchor = None;
                } else if was_fwd {
                    c.offset = nb;
                    c.anchor = Some(na);
                } else {
                    c.offset = na;
                    c.anchor = Some(nb);
                }
            }
            dedupe_carets(&mut s.carets);
            s.goal_x = None;
            Self::reset_escalate(s);
        });
        self.bump();
        true
    }

    fn outdent(&self) {
        let indent_w = self.indent.chars().count().max(1);
        let source = self.source.clone();

        let take_block = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let buf = s.engine.buffer();
            let lines = buf.lines();
            let total_b = buf.len_bytes();
            let mut touched: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
            let mut any_multi = false;
            for c in s.carets.iter() {
                match c.selected() {
                    Some((a, b)) => {
                        let (a, b) = (a.min(len), b.min(len));
                        if a >= b {
                            continue;
                        }
                        let (ab, bb) = (s.engine.to_bytes(a), s.engine.to_bytes(b));
                        let l0 = lines.line_of(ab);
                        let (mut l1, c1) = lines.line_col(bb.min(total_b));
                        if c1 == 0 && l1 > l0 {
                            l1 -= 1;
                        }
                        if l1 > l0 {
                            any_multi = true;
                        }
                        for l in l0..=l1 {
                            touched.insert(l);
                        }
                    }
                    None => {
                        let cb = s.engine.to_bytes(c.offset.min(len));
                        touched.insert(lines.line_of(cb));
                    }
                }
            }
            s.carets.len() > 1 || any_multi || touched.len() > 1
        });
        if take_block {
            self.with_state(|s| {
                source.ensure(&mut s.engine);
                let len = s.engine.len_chars();
                let buf = s.engine.buffer();
                let lines = buf.lines();
                let total_b = buf.len_bytes();
                let mut touched: std::collections::BTreeSet<usize> =
                    std::collections::BTreeSet::new();
                for c in s.carets.iter() {
                    match c.selected() {
                        Some((a, b)) => {
                            let (a, b) = (a.min(len), b.min(len));
                            if a >= b {
                                continue;
                            }
                            let (ab, bb) = (s.engine.to_bytes(a), s.engine.to_bytes(b));
                            let l0 = lines.line_of(ab);
                            let (mut l1, c1) = lines.line_col(bb.min(total_b));
                            if c1 == 0 && l1 > l0 {
                                l1 -= 1;
                            }
                            for l in l0..=l1 {
                                touched.insert(l);
                            }
                        }
                        None => {
                            let cb = s.engine.to_bytes(c.offset.min(len));
                            touched.insert(lines.line_of(cb));
                        }
                    }
                }
                let mut ranges = Vec::new();
                let mut take_of: std::collections::BTreeMap<usize, usize> =
                    std::collections::BTreeMap::new();
                for &line in touched.iter() {
                    let (ls, le) = lines.line_range(line);
                    let head = buf.substring(ls..le.min(ls + indent_w + 1));
                    let take = head
                        .chars()
                        .take_while(|&c| c == ' ' || c == '\t')
                        .take(indent_w)
                        .map(|c| c.len_utf8())
                        .sum::<usize>();
                    take_of.insert(line, take);
                    if take > 0 {
                        ranges.push(ls..ls + take);
                    }
                }

                let map = |pos: usize| -> usize {
                    let (line, _) = lines.line_col(pos.min(total_b));
                    let mut sub = 0usize;
                    for (&l, &take) in take_of.iter() {
                        if l > line {
                            break;
                        }
                        if l < line || lines.line_start(l) + take <= pos {
                            sub += take;
                        }
                    }
                    pos.saturating_sub(sub)
                };

                let ends: Vec<(usize, usize)> = s
                    .carets
                    .iter()
                    .map(|c| {
                        let (a, b) = c.ends();
                        let (a, b) = (a.min(len), b.min(len));
                        (map(s.engine.to_bytes(a)), map(s.engine.to_bytes(b)))
                    })
                    .collect();
                if !ranges.is_empty() {
                    s.engine.delete_many(ranges);
                    source.commit(&mut s.engine);
                }
                let new_len = s.engine.len_chars();
                for (c, (na, nb)) in s.carets.iter_mut().zip(ends.iter()) {
                    let (na, nb) = (
                        s.engine.to_chars(*na).min(new_len),
                        s.engine.to_chars(*nb).min(new_len),
                    );
                    let was_fwd = c.offset >= c.anchor.unwrap_or(c.offset);
                    if na == nb {
                        c.offset = na;
                        c.anchor = None;
                    } else if was_fwd {
                        c.offset = nb;
                        c.anchor = Some(na);
                    } else {
                        c.offset = na;
                        c.anchor = Some(nb);
                    }
                }
                dedupe_carets(&mut s.carets);
                s.goal_x = None;
                Self::reset_escalate(s);
            });
            self.bump();
            return;
        }

        let moved = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let caret = Self::main_of(s).offset.min(len);
            let caret_b = s.engine.to_bytes(caret);
            let lines = s.engine.buffer().lines();
            let start = lines.line_start(lines.line_of(caret_b));
            let prefix = s.engine.buffer().substring(start..caret_b);
            let mut strip = 0usize;
            for c in prefix.chars().rev().take(indent_w) {
                if c == ' ' || c == '\t' {
                    strip += c.len_utf8();
                } else {
                    break;
                }
            }
            if strip == 0 || caret_b == start {
                return None;
            }
            s.engine.delete(caret_b - strip..caret_b);
            source.commit(&mut s.engine);
            Some(s.engine.to_chars(caret_b - strip))
        });
        if let Some(caret) = moved {
            self.with_state(|s| {
                Self::main_mut(s).offset = caret;
                Self::main_mut(s).anchor = None;
                s.goal_x = None;
                Self::reset_escalate(s);
            });
            self.bump();
        }
    }

    pub const LINK_PLACEHOLDER: &'static str = "https://example.com";

    fn word_at(engine: &BufferEngine, text: &str, caret: usize) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let len = chars.len();
        let c = caret.min(len);
        let on_word = |i: usize| chars.get(i).is_some_and(|c| is_word_char(*c));
        if !(on_word(c) || (c > 0 && on_word(c - 1))) {
            return None;
        }
        let buf = engine.buffer();
        let b = engine.to_bytes(c);
        let sb = sequoia_buffer::word_start_before(buf, b);
        let eb = sequoia_buffer::word_end_after(buf, b);
        if sb >= eb {
            return None;
        }
        let (a, z) = (engine.to_chars(sb), engine.to_chars(eb));
        if a < z { Some((a, z)) } else { None }
    }

    fn line_at(engine: &BufferEngine, len_chars: usize, caret: usize) -> (usize, usize) {
        let cb = engine.to_bytes(caret.min(len_chars));
        let lines = engine.buffer().lines();
        let (bs, be) = lines.line_range(lines.line_of(cb));
        let total_b = engine.to_bytes(len_chars);
        let s = engine.to_chars(bs);
        let e = if be < total_b {
            engine.to_chars(be) + 1
        } else {
            engine.to_chars(be)
        };
        (s, e.min(len_chars))
    }

    fn toggle_flag(&self, flag: StyleFlag) {
        if !self.editable {
            return;
        }
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let snapshot = s.engine.styled_buffer().to_string();

            let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(s.carets.len());
            for c in s.carets.iter() {
                let r = match c.selected() {
                    Some((a, b)) => {
                        let (a, b) = (a.min(len), b.min(len));
                        if a < b { Some((a, b)) } else { None }
                    }
                    None => Self::word_at(&s.engine, &snapshot, c.offset),
                };
                if let Some(r) = r {
                    ranges.push(r);
                }
            }
            if ranges.is_empty() {
                return;
            }
            for (a, b) in ranges {
                let sb = s.engine.to_bytes(a);
                let eb = s.engine.to_bytes(b);
                if sb >= eb {
                    continue;
                }
                let spans: Vec<StyledSpan> = s.engine.styled_buffer().spans().to_vec();

                let mut covered = sb;
                let mut all_set = true;
                for sp in spans.iter() {
                    if sp.end <= covered {
                        continue;
                    }
                    if sp.start > covered {
                        all_set = false;
                        break;
                    }
                    if !flag.get(&sp.attr) {
                        all_set = false;
                        break;
                    }
                    covered = covered.max(sp.end);
                    if covered >= eb {
                        break;
                    }
                }
                if covered < eb {
                    all_set = false;
                }
                if all_set {
                    let pieces: Vec<(usize, usize, SpanAttr)> = spans
                        .iter()
                        .filter(|sp| sp.start < eb && sb < sp.end)
                        .map(|sp| {
                            let ps = sp.start.max(sb);
                            let pe = sp.end.min(eb);
                            let mut attr = sp.attr.clone();
                            flag.set(&mut attr, false);
                            (ps, pe, attr)
                        })
                        .collect();
                    for (ps, pe, attr) in pieces {
                        s.engine.set_attr(ps..pe, attr);
                    }
                } else {
                    let mut bounds = vec![sb, eb];
                    for sp in spans.iter() {
                        if sp.start > sb && sp.start < eb {
                            bounds.push(sp.start);
                        }
                        if sp.end > sb && sp.end < eb {
                            bounds.push(sp.end);
                        }
                    }
                    bounds.sort_unstable();
                    bounds.dedup();
                    for w in bounds.windows(2) {
                        let (ps, pe) = (w[0], w[1]);
                        let mut attr = spans
                            .iter()
                            .find(|sp| sp.start <= ps && pe <= sp.end)
                            .map(|sp| sp.attr.clone())
                            .unwrap_or_else(SpanAttr::plain);
                        flag.set(&mut attr, true);
                        s.engine.set_attr(ps..pe, attr);
                    }
                }
            }
            source.commit(&mut s.engine);

            let new_len = s.engine.len_chars();
            for c in s.carets.iter_mut() {
                c.offset = c.offset.min(new_len);
                if let Some(an) = c.anchor {
                    c.anchor = Some(an.min(new_len));
                    if c.anchor == Some(c.offset) {
                        c.anchor = None;
                    }
                }
            }
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    pub fn toggle_bold(&self) {
        self.toggle_flag(StyleFlag::Bold);
    }

    pub fn toggle_italic(&self) {
        self.toggle_flag(StyleFlag::Italic);
    }

    pub fn toggle_underline(&self) {
        self.toggle_flag(StyleFlag::Underline);
    }

    pub fn toggle_strike(&self) {
        self.toggle_flag(StyleFlag::Strike);
    }

    pub fn apply_link(&self) {
        self.apply_link_url(Self::LINK_PLACEHOLDER);
    }

    pub fn apply_link_url(&self, url: &str) {
        if !self.editable {
            return;
        }
        let source = self.source.clone();
        let url = url.to_string();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let snapshot = s.engine.styled_buffer().to_string();
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            for c in s.carets.iter() {
                let r = match c.selected() {
                    Some((a, b)) => {
                        let (a, b) = (a.min(len), b.min(len));
                        if a < b { Some((a, b)) } else { None }
                    }
                    None => Self::word_at(&s.engine, &snapshot, c.offset),
                };
                if let Some(r) = r {
                    ranges.push(r);
                }
            }
            if ranges.is_empty() {
                return;
            }
            let mut mids: Vec<usize> = Vec::with_capacity(ranges.len());
            for (a, b) in &ranges {
                let sb = s.engine.to_bytes(*a);
                let eb = s.engine.to_bytes(*b);
                if sb < eb {
                    s.engine.set_attr(sb..eb, SpanAttr::link(url.clone()));
                }
                mids.push(a + (b - a) / 2);
            }
            source.commit(&mut s.engine);
            let new_len = s.engine.len_chars();
            for (c, m) in s.carets.iter_mut().zip(mids.iter()) {
                c.offset = (*m).min(new_len);
                c.anchor = None;
            }
            dedupe_carets(&mut s.carets);
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
    }

    fn on_style_shortcut(&self, key: &KeyEvent) -> bool {
        let cmd =
            key.modifiers.contains(Modifiers::CONTROL) || key.modifiers.contains(Modifiers::SUPER);
        if !cmd || key.modifiers.contains(Modifiers::ALT) {
            return false;
        }
        let Some(c) = key.key.char().map(|c| c.to_ascii_lowercase()) else {
            return false;
        };
        match c {
            'b' => {
                if self.editable {
                    self.toggle_bold();
                }
                true
            }
            'i' => {
                if self.editable {
                    self.toggle_italic();
                }
                true
            }
            'u' => {
                if self.editable {
                    self.toggle_underline();
                }
                true
            }
            'k' => {
                if self.editable {
                    self.apply_link();
                }
                true
            }
            _ => false,
        }
    }

    fn try_auto_close(&self, c: char) -> bool {
        let (open, close): (&str, &str) = match c {
            '*' => ("**", "**"),
            '_' => ("_", "_"),
            '`' => ("`", "`"),
            _ => return false,
        };
        if !self.editable {
            return false;
        }
        let source = self.source.clone();
        enum Role {
            Hop(usize),
            Wrap(usize, usize, usize),
            Plain(usize),
        }
        let plan = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let snapshot = s.engine.styled_buffer().to_string();
            let snap_chars: Vec<char> = snapshot.chars().collect();
            let mut roles: Vec<Role> = Vec::with_capacity(s.carets.len());
            for (i, caret) in s.carets.iter().enumerate() {
                if let Some((a, b)) = caret.selected() {
                    let (a, b) = (a.min(len), b.min(len));
                    if a < b {
                        roles.push(Role::Wrap(i, a, b));
                        continue;
                    }
                }
                let p = caret.offset.min(len);

                let tail: String = snap_chars[p..].iter().collect();
                if tail.starts_with(close) {
                    roles.push(Role::Hop(i));
                    continue;
                }
                match Self::word_at(&s.engine, &snapshot, p) {
                    Some((w0, w1)) => roles.push(Role::Wrap(i, w0, w1)),
                    None => roles.push(Role::Plain(i)),
                }
            }
            let _ = open;
            Some(roles)
        });
        let Some(roles) = plan else { return false };
        let has_wrap = roles.iter().any(|r| matches!(r, Role::Wrap(..)));
        let has_hop = roles.iter().any(|r| matches!(r, Role::Hop(_)));
        if !has_wrap && !has_hop {
            return false;
        }
        let single = c.to_string();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            if !has_wrap {
                let snapshot = s.engine.styled_buffer().to_string();
                let snap_chars: Vec<char> = snapshot.chars().collect();
                for (i, caret) in s.carets.iter_mut().enumerate() {
                    let still_hop = roles.iter().any(|r| matches!(r, Role::Hop(j) if *j == i));
                    if !still_hop {
                        continue;
                    }
                    let p = caret.offset.min(len);
                    let tail: String = snap_chars[p..].iter().collect();
                    let step = if tail.starts_with(close) {
                        close.chars().count()
                    } else {
                        0
                    };
                    caret.offset = (p + step).min(len);
                    caret.anchor = None;
                }
                Self::reset_escalate(s);
                s.goal_x = None;
                return;
            }

            let mut pairs: Vec<(usize, String, usize)> = Vec::new();

            let mut bases: Vec<(usize, usize)> = Vec::with_capacity(roles.len());
            for r in roles.iter() {
                match r {
                    Role::Wrap(i, a, b) => {
                        let ab = s.engine.to_bytes((*a).min(len));
                        let bb = s.engine.to_bytes((*b).min(len));
                        pairs.push((ab, open.to_string(), *a));
                        pairs.push((bb, close.to_string(), *b));
                        bases.push((*i, *b));
                    }
                    Role::Plain(i) => {
                        let c = s.carets[*i].offset.min(len);
                        pairs.push((s.engine.to_bytes(c), single.clone(), c));
                        bases.push((*i, c));
                    }
                    Role::Hop(i) => {
                        bases.push((*i, s.carets[*i].offset.min(len)));
                    }
                }
            }

            let added: usize = pairs.iter().map(|(_, t, _)| t.chars().count()).sum();
            if let Some(max) = self.max_length
                && s.engine.len_chars() + added > max
            {
                return;
            }

            let mut byte_to_char: std::collections::HashMap<usize, usize> =
                std::collections::HashMap::new();
            for (pb, _, pc) in pairs.iter() {
                byte_to_char.entry(*pb).or_insert(*pc);
            }

            let mut ordered = pairs.clone();
            ordered.sort_by_key(|b| std::cmp::Reverse(b.0));

            let mut applied: Vec<(usize, usize)> = Vec::new();
            let mut used: std::collections::HashSet<usize> = std::collections::HashSet::new();
            let mut k = 0usize;
            while k < ordered.len() {
                let mut j = k + 1;
                while j < ordered.len() && ordered[j].1 == ordered[k].1 {
                    j += 1;
                }
                let mut pts: Vec<usize> = ordered[k..j].iter().map(|(p, _, _)| *p).collect();
                pts.sort_unstable();
                pts.dedup();
                let fresh: Vec<usize> = pts.into_iter().filter(|p| used.insert(*p)).collect();
                if !fresh.is_empty() {
                    let text = ordered[k].1.clone();
                    let clen = text.chars().count();
                    for p in fresh.iter() {
                        if let Some(&pc) = byte_to_char.get(p) {
                            applied.push((pc, clen));
                        }
                    }
                    s.engine.insert_at_many(fresh, &text);
                }
                k = j;
            }
            if let Some(max) = self.max_lines {
                s.engine.enforce_max_lines(max);
            }
            source.commit(&mut s.engine);

            applied.sort_unstable();
            let new_len = s.engine.len_chars();
            for (i, base_ch) in bases {
                let add: usize = applied
                    .iter()
                    .filter(|(pc, _)| *pc <= base_ch)
                    .map(|(_, l)| l)
                    .sum();
                s.carets[i].offset = (base_ch + add).min(new_len);
                s.carets[i].anchor = None;
            }
            dedupe_carets(&mut s.carets);
            Self::reset_escalate(s);
            s.goal_x = None;
        });
        self.bump();
        true
    }

    fn undo(&self) {
        if !self.editable {
            return;
        }
        let source = self.source.clone();
        let restored = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let text_before = s.engine.styled_buffer().to_string();
            match s.engine.undo() {
                Some((a, b)) => {
                    source.commit(&mut s.engine);
                    if s.engine.styled_buffer().to_string() == text_before {
                        let len = s.engine.len_chars();
                        for c in s.carets.iter_mut() {
                            c.offset = c.offset.min(len);
                            if let Some(an) = c.anchor {
                                c.anchor = Some(an.min(len));
                                if c.anchor == Some(c.offset) {
                                    c.anchor = None;
                                }
                            }
                        }
                    } else {
                        let at = s.engine.to_chars(a).min(s.engine.len_chars());
                        s.carets = vec![Caret::collapsed(at)];
                        let _ = b;
                    }
                    s.goal_x = None;
                    Self::reset_escalate(s);
                    true
                }
                None => false,
            }
        });
        if restored {
            self.bump();
        }
    }

    fn redo(&self) {
        if !self.editable {
            return;
        }
        let source = self.source.clone();
        let restored = self.with_state(|s| {
            source.ensure(&mut s.engine);
            let text_before = s.engine.styled_buffer().to_string();
            match s.engine.redo() {
                Some((a, b)) => {
                    source.commit(&mut s.engine);
                    if s.engine.styled_buffer().to_string() == text_before {
                        let len = s.engine.len_chars();
                        for c in s.carets.iter_mut() {
                            c.offset = c.offset.min(len);
                            if let Some(an) = c.anchor {
                                c.anchor = Some(an.min(len));
                                if c.anchor == Some(c.offset) {
                                    c.anchor = None;
                                }
                            }
                        }
                        let _ = a;
                    } else {
                        let at = s.engine.to_chars(b).min(s.engine.len_chars());
                        s.carets = vec![Caret::collapsed(at)];
                    }
                    s.goal_x = None;
                    Self::reset_escalate(s);
                    true
                }
                None => false,
            }
        });
        if restored {
            self.bump();
        }
    }

    fn escalate_select(&self) {
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            if s.carets.is_empty() {
                s.carets.push(Caret::default());
            }
            let snapshot = s.engine.styled_buffer().to_string();
            let main = s.carets[0];
            let cur_sel = main.selected().map(|(a, b)| (a.min(len), b.min(len)));
            let (ns, ne, level) = match s.escalate {
                0 => match cur_sel {
                    None => match Self::word_at(&s.engine, &snapshot, main.offset) {
                        Some((w0, w1)) => (w0, w1, 1),

                        None => {
                            let (l0, l1) = Self::line_at(&s.engine, len, main.offset);
                            (l0, l1, 2)
                        }
                    },
                    Some((a, b)) if a == b => match Self::word_at(&s.engine, &snapshot, a) {
                        Some((w0, w1)) => (w0, w1, 1),
                        None => {
                            let (l0, l1) = Self::line_at(&s.engine, len, a);
                            (l0, l1, 2)
                        }
                    },

                    Some(_) => (0, len, 3),
                },
                1 => {
                    let (l0, l1) = Self::line_at(&s.engine, len, s.escalate_base);
                    (l0, l1, 2)
                }
                _ => (0, len, 3),
            };
            let base = if s.escalate == 0 {
                main.offset.min(len)
            } else {
                s.escalate_base
            };
            s.carets = vec![Caret {
                offset: ne,
                anchor: if ns == ne { None } else { Some(ns) },
            }];
            s.escalate = level;
            s.escalate_base = base;
            s.goal_x = None;
        });
        self.bump();
    }

    /// Handles a pointer press/move against the color swatches and
    /// the open color picker. Returns true when the event was
    /// consumed (picker opened/used), false to let normal caret
    /// handling proceed. `pos` is in window coordinates.
    fn picker_pointer(&self, pos: Point, widget: Rect, is_down: bool) -> bool {
        #[derive(PartialEq)]
        enum Act {
            None,
            Consumed,
            Apply,
        }
        let mut act = Act::None;
        self.with_state(|s| {
            if s.picker.is_some() {
                let mut outside = false;
                if let Some(picker) = &mut s.picker {
                    if picker.sv.contains(pos) {
                        picker.sat =
                            ((pos.x - picker.sv.left()) / picker.sv.size.width).clamp(0.0, 1.0);
                        picker.val = 1.0
                            - ((pos.y - picker.sv.top()) / picker.sv.size.height).clamp(0.0, 1.0);
                        act = Act::Apply;
                    } else if picker.hue_rect.contains(pos) {
                        picker.hue_deg = 360.0
                            * ((pos.x - picker.hue_rect.left()) / picker.hue_rect.size.width)
                                .clamp(0.0, 1.0);
                        act = Act::Apply;
                    } else if picker.panel.contains(pos) {
                        act = Act::Consumed;
                    } else {
                        outside = true;
                    }
                }
                if outside {
                    // Click outside the panel closes the picker; the
                    // press may then open another swatch below or
                    // fall through to normal caret handling.
                    s.picker = None;
                }
            }
            if s.picker.is_none()
                && is_down
                && let Some((rect, range, color)) =
                    s.swatches.iter().find(|(r, _, _)| r.contains(pos)).cloned()
            {
                open_color_picker(&mut s.picker, rect, range, color, widget);
                act = Act::Consumed;
            }
        });
        match act {
            Act::Apply => {
                self.apply_picker_color();
                self.bump();
                true
            }
            Act::Consumed => {
                self.bump();
                true
            }
            Act::None => false,
        }
    }

    /// Writes the picker's current HSV color back into the document
    /// as a `#RRGGBB` word replacing the edited hex word.
    fn apply_picker_color(&self) {
        let source = self.source.clone();
        self.with_state(|s| {
            let Some(picker) = s.picker.clone() else {
                return;
            };
            source.ensure(&mut s.engine);
            let color = hsv_to_rgb(picker.hue_deg, picker.sat, picker.val);
            let (r, g, b) = color.to_rgb8();
            let hex = format!("#{r:02X}{g:02X}{b:02X}");
            let range = picker.byte_range.clone();
            if range.start > range.end || range.end > s.engine.to_bytes(s.engine.len_chars()) {
                return;
            }
            s.engine.delete(range.clone());
            s.engine.insert(range.start, &hex);
            source.commit(&mut s.engine);
            if let Some(p) = &mut s.picker {
                p.byte_range = range.start..range.start + hex.len();
            }
        });
    }

    fn handle_click(&self, caret: usize, extend: bool, alt: bool, now_ms: u128) {
        const TRIPLE_MS: u128 = 500;
        let source = self.source.clone();
        if alt {
            self.with_state(|s| {
                source.ensure(&mut s.engine);
                let caret = caret.min(s.engine.len_chars());
                if let Some(idx) = s.carets.iter().position(|c| c.offset == caret) {
                    if s.carets.len() > 1 {
                        s.carets.remove(idx);
                        if let Some(ad) = s.alt_drag {
                            if ad == idx {
                                s.alt_drag = None;
                            } else if ad > idx {
                                s.alt_drag = Some(ad - 1);
                            }
                        }
                    } else {
                        s.carets[0].move_to(caret, extend);
                    }
                } else {
                    s.carets.push(Caret::collapsed(caret));
                    s.alt_drag = Some(s.carets.len() - 1);
                }
                Self::reset_escalate(s);
                s.goal_x = None;
            });
            self.bump();
            return;
        }
        if extend {
            self.set_caret_extend(caret, true);
            return;
        }
        self.with_state(|s| {
            source.ensure(&mut s.engine);
            let len = s.engine.len_chars();
            let caret = caret.min(len);
            let chained = match s.last_click_ms {
                Some(t) => now_ms.saturating_sub(t) <= TRIPLE_MS,
                None => false,
            };

            s.click_count = if chained { s.click_count + 1 } else { 1 };
            s.last_click_ms = Some(now_ms);
            s.last_click_pos = caret;
            s.alt_drag = None;
            match s.click_count % 3 {
                1 => {
                    s.carets = vec![Caret::collapsed(caret)];
                    Self::reset_escalate(s);
                }
                2 => {
                    let snapshot = s.engine.styled_buffer().to_string();
                    match Self::word_at(&s.engine, &snapshot, caret) {
                        Some((w0, w1)) => {
                            s.carets = vec![Caret {
                                offset: w1,
                                anchor: Some(w0),
                            }];
                            s.escalate = 1;
                            s.escalate_base = caret;
                        }
                        None => {
                            s.carets = vec![Caret::collapsed(caret)];
                            Self::reset_escalate(s);
                        }
                    }
                }
                _ => {
                    let (l0, l1) = Self::line_at(&s.engine, len, caret);
                    s.carets = vec![Caret {
                        offset: l1,
                        anchor: if l0 == l1 { None } else { Some(l0) },
                    }];
                    s.escalate = 2;
                    s.escalate_base = caret;
                }
            }
            s.goal_x = None;
        });
        self.bump();
    }

    fn on_key(&self, key: &KeyEvent, ctx: &mut EventCtx) {
        // Esc closes the color picker first.
        if key.key == Key::ESCAPE && self.with_state(|s| s.picker.is_some()) {
            self.with_state(|s| s.picker = None);
            self.bump();
            ctx.handled();
            return;
        }
        let extend = key.modifiers.contains(Modifiers::SHIFT);
        let composing = self.with_state(|s| !s.preedit.is_empty());
        let ctrl =
            key.modifiers.contains(Modifiers::CONTROL) || key.modifiers.contains(Modifiers::SUPER);
        let alt = key.modifiers.contains(Modifiers::ALT);
        match key.key {
            Key::BACKSPACE => {
                if !ctrl {
                    self.backspace(false);
                } else {
                    self.backspace(true);
                }
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::DELETE => {
                if !ctrl {
                    self.delete(false);
                } else {
                    self.delete(true);
                }
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ARROW_LEFT => {
                if ctrl || alt {
                    self.move_word(-1, extend);
                } else {
                    self.move_caret(-1, extend);
                }
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ARROW_RIGHT => {
                if ctrl || alt {
                    self.move_word(1, extend);
                } else {
                    self.move_caret(1, extend);
                }
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ARROW_UP => {
                self.move_vertical_ctx(-1, extend, ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ARROW_DOWN => {
                self.move_vertical_ctx(1, extend, ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::HOME => {
                self.move_home(extend, ctrl, ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::END => {
                self.move_end(extend, ctrl, ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::PAGE_UP => {
                let vp = self.with_state(|s| s.viewport);
                self.move_page(-1, extend, vp.height, self.line_height(), ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::PAGE_DOWN => {
                let vp = self.with_state(|s| s.viewport);
                self.move_page(1, extend, vp.height, self.line_height(), ctx);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ENTER => {
                self.on_enter();
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::TAB => {
                self.on_tab(extend);
                self.ensure_caret_visible_ctx(ctx);
                ctx.handled();
            }
            Key::ESCAPE => {
                let had = self.with_state(|s| {
                    let had = s.carets.iter().any(|c| c.anchor.is_some())
                        || s.carets.len() > 1
                        || !s.preedit.is_empty();
                    s.carets.truncate(1);
                    if s.carets.is_empty() {
                        s.carets.push(Caret::default());
                    }
                    s.carets[0].anchor = None;
                    s.preedit.clear();
                    s.goal_x = None;
                    Self::reset_escalate(s);
                    had
                });
                if had {
                    self.bump();
                }
                ctx.handled();
            }
            Key::SPACE => {
                if composing {
                    ctx.handled();
                    return;
                }
                if extend || ctrl || alt {
                    if extend && !ctrl && !alt {
                        self.move_caret(1, true);
                        self.ensure_caret_visible_ctx(ctx);
                    }
                    ctx.handled();
                } else if self.editable {
                    self.insert_str(" ");
                    self.ensure_caret_visible_ctx(ctx);
                    ctx.handled();
                } else {
                    ctx.handled();
                }
            }
            other => {
                if let Some(c) = other.char()
                    && !c.is_control()
                {
                    if ctrl || alt {
                        ctx.handled();
                        return;
                    }
                    if composing {
                        ctx.handled();
                        return;
                    }
                    if self.editable {
                        if !self.try_auto_close(c) {
                            let mut s = String::new();
                            s.push(c);
                            self.insert_str(&s);
                        }
                        self.ensure_caret_visible_ctx(ctx);
                    }
                    ctx.handled();
                } else {
                    ctx.handled();
                }
            }
        }
    }

    fn move_vertical_ctx(&self, dir: isize, extend: bool, ctx: &mut EventCtx) {
        self.move_visual(dir, 1, extend, ctx);
        self.bump();
    }

    fn ensure_caret_visible_ctx(&self, ctx: &mut EventCtx) {
        let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
        let size = self.resolved_font_size(&theme);
        let weight = self.font_weight();
        let line_h = self.resolved_line_height(&theme);
        let layout = self.event_layout(ctx);
        let caret = self.caret();
        let ri = layout.row_of(caret);
        let Some(row) = layout.rows.get(ri) else {
            return;
        };
        let col = caret.saturating_sub(row.start).min(row.end - row.start);
        let x = row_prefix_x(ctx, &layout, row, col, size, weight);
        self.ensure_visible(x, ri, line_h);
    }

    fn ensure_visible(&self, caret_x: f32, line: usize, line_h: f32) {
        let changed = self.with_state(|s| {
            if s.viewport.is_empty() || line_h <= 0.0 {
                return false;
            }
            let before = s.scroll;
            apply_ensure_visible(s, self.pad_x, self.pad_y, caret_x, line, line_h);
            if self.soft_wrap {
                s.scroll.x = 0.0;
            }
            s.scroll != before
        });
        if changed {
            let s = self.with_state(|s| s.scroll);
            if let Some(f) = &self.on_scroll {
                f(s);
            }
            self.bump();
        }
    }

    fn on_ime(&self, ime: &ImeEvent) {
        if self.disabled {
            return;
        }
        if !self.editable {
            if ime == &ImeEvent::Disabled {
                let had = self.with_state(|s| {
                    let had = !s.preedit.is_empty();
                    s.preedit.clear();
                    had
                });
                if had {
                    self.bump();
                }
            }
            return;
        }
        match ime {
            ImeEvent::Enabled => {}
            ImeEvent::Preedit { value, cursor } => {
                self.with_state(|s| {
                    s.preedit = value.clone();
                    s.preedit_cursor = *cursor;
                });
                self.bump();
            }
            ImeEvent::Commit(value) => {
                self.with_state(|s| {
                    s.preedit.clear();
                    s.preedit_cursor = None;
                });
                self.insert_str(&sanitize_multiline(value));
            }
            ImeEvent::Disabled => {
                let had = self.with_state(|s| {
                    let had = !s.preedit.is_empty();
                    s.preedit.clear();
                    s.preedit_cursor = None;
                    had
                });
                if had {
                    self.bump();
                }
            }

            _ => {}
        }
    }

    fn on_clipboard_key(&self, key: &KeyEvent, ctx: &mut EventCtx) -> bool {
        let cmd =
            key.modifiers.contains(Modifiers::CONTROL) || key.modifiers.contains(Modifiers::SUPER);
        if !cmd {
            return false;
        }
        let Some(c) = key.key.char().map(|c| c.to_ascii_lowercase()) else {
            return false;
        };

        if c == 'z' && !key.modifiers.contains(Modifiers::SHIFT) {
            self.undo();
            return true;
        }
        if c == 'y' || (c == 'z' && key.modifiers.contains(Modifiers::SHIFT)) {
            self.redo();
            return true;
        }
        if !matches!(c, 'c' | 'x' | 'v' | 'a') {
            return false;
        }
        if c == 'a' {
            self.escalate_select();
            return true;
        }
        let Some(clip) = ctx.environment.get::<SharedClipboard>() else {
            return true;
        };
        match c {
            'c' => {
                if let Some(sel) = self.selected_text() {
                    clip.0.set_text(&sel);
                } else {
                    clip.0.set_text(&self.source.get_text());
                }
            }
            'x' => {
                if !self.editable {
                    return true;
                }
                if let Some(sel) = self.selected_text() {
                    clip.0.set_text(&sel);
                    self.delete_selection();
                } else {
                    clip.0.set_text(&self.source.get_text());
                    self.source.set_text(String::new());
                    self.with_state(|s| {
                        s.carets = vec![Caret::collapsed(0)];
                        s.goal_x = None;
                    });
                    self.bump();
                }
            }
            _ => {
                if !self.editable {
                    return true;
                }
                if let Some(paste) = clip.0.get_text() {
                    self.insert_str(&sanitize_multiline(&paste));
                }
            }
        }
        true
    }

    fn caret_at_visual(
        &self,
        ctx: &mut EventCtx,
        layout: &VisualLayout,
        row_idx: usize,
        cx: f32,
        size: f32,
        weight: FontWeight,
    ) -> usize {
        let Some(row) = layout.rows.get(row_idx) else {
            return 0;
        };
        let text = layout.row_text(row);
        // Undo the inline swatch reservations: x positions after a
        // swatch are shifted right by SWATCH_PX + SWATCH_GAP each.
        let hexes = row_hexes(&text);
        let mut shift = 0.0f32;
        let mut col = text.chars().count();
        for hex in &hexes {
            let x_start = ctx.text_width_weighted(&text[..hex.byte_start], size, weight) + shift;
            if cx < x_start {
                col = ctx.char_index_from_x(&text, size, weight, (cx - shift).max(0.0));
                break;
            }
            if cx < x_start + SWATCH_PX + SWATCH_GAP {
                col = hex.start_col;
                break;
            }
            shift += SWATCH_PX + SWATCH_GAP;
            col = ctx.char_index_from_x(&text, size, weight, (cx - shift).max(0.0));
        }
        if hexes.is_empty() {
            col = ctx.char_index_from_x(&text, size, weight, cx);
        }
        let col = col.min(row.end - row.start);
        row.start + col
    }
}

fn clamp_scroll(
    scroll: Vec2,
    content_w: f32,
    content_h: f32,
    viewport: Size,
    pad: (f32, f32),
) -> Vec2 {
    let max_x = (content_w + pad.0 * 2.0 - viewport.width).max(0.0);
    let max_y = (content_h + pad.1 * 2.0 - viewport.height).max(0.0);
    Vec2::new(
        if viewport.width <= 0.0 {
            scroll.x.max(0.0)
        } else {
            scroll.x.clamp(0.0, max_x)
        },
        if viewport.height <= 0.0 {
            scroll.y.max(0.0)
        } else {
            scroll.y.clamp(0.0, max_y)
        },
    )
}

fn apply_ensure_visible(
    s: &mut AreaState,
    pad_x: f32,
    pad_y: f32,
    caret_x: f32,
    line: usize,
    line_h: f32,
) {
    let vp = s.viewport;
    if vp.is_empty() {
        return;
    }
    let cx = pad_x + caret_x;
    if cx < s.scroll.x + SCROLL_MARGIN {
        s.scroll.x = (cx - SCROLL_MARGIN).max(0.0);
    } else if cx + CARET_W + SCROLL_MARGIN > s.scroll.x + vp.width {
        s.scroll.x = (cx + CARET_W + SCROLL_MARGIN - vp.width).max(0.0);
    }
    let top = pad_y + line as f32 * line_h;
    if top < s.scroll.y {
        s.scroll.y = top.max(0.0);
    } else if top + line_h > s.scroll.y + vp.height {
        s.scroll.y = (top + line_h - vp.height).max(0.0);
    }
}

impl View for TextArea {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        !self.disabled
    }

    fn autofocus(&self) -> bool {
        self.autofocus && !self.disabled
    }

    fn accepts_text_input(&self) -> bool {
        !self.disabled
    }

    fn accessibility(&self) -> Option<sequoia_view::Accessible> {
        let text = self.source.get_text();
        let value: String = text.chars().take(4096).collect();
        Some(
            sequoia_view::Accessible::new(
                sequoia_view::AccessibleRole::TextArea,
                if self.placeholder.is_empty() {
                    "pole tekstowe".to_string()
                } else {
                    self.placeholder.clone()
                },
            )
            .value(value)
            .caret(Some(self.caret()))
            .selection(self.selection())
            .disabled(self.disabled),
        )
    }

    fn ime_caret_rect(&self) -> Option<Rect> {
        self.with_state(|s| s.caret_rect)
    }

    fn accepts_tab(&self) -> bool {
        self.accept_tab && !self.disabled
    }

    fn has_visual_state(&self) -> bool {
        true
    }

    fn clip_self(&self) -> bool {
        true
    }

    fn clip_radius(&self) -> f32 {
        self.radius
            .or_else(|| self.appearance.and_then(|s| s.radius))
            .unwrap_or(3.0)
            .max(0.0)
    }

    fn reuse_state(&self, old: &Self) {
        if !Rc::ptr_eq(&self.state, &old.state) {
            *self.state.borrow_mut() = old.state.borrow().clone();
        }
        self.revision.set(old.revision.get_untracked());
    }

    fn keyed_children(&self) -> Option<Vec<(u64, AnyView)>> {
        self.source.track();
        let _ = self.revision.get();

        Some(Vec::new())
    }

    fn cursor_icon(&self, _state: VisualState) -> CursorIcon {
        if self.disabled {
            CursorIcon::Default
        } else {
            CursorIcon::Text
        }
    }

    fn layout_style(&self) -> LayoutStyle {
        let mut s = self.style;
        s.margin = self.margin;
        s
    }

    fn intrinsic_size(&self, ctx: &mut LayoutCtx) -> Option<Size> {
        let size = self
            .font_size
            .or_else(|| self.appearance.and_then(|s| s.font_size))
            .unwrap_or(14.0);
        let weight = self.font_weight();
        let line_h = self.line_height();
        let text = self.source.get_text();
        let lines = split_lines(&text);
        let mut w: f32 = 0.0;
        for line in &lines {
            w = w.max(ctx.text_width_weighted(line, size, weight));
        }
        if !self.placeholder.is_empty() && text.is_empty() {
            for line in split_lines(&self.placeholder) {
                w = w.max(ctx.text_width_weighted(line, size, weight));
            }
        }
        let mut rows = lines.len().max(self.min_lines).max(1);
        if let Some(max) = self.max_lines {
            rows = rows.min(max.max(1));
        }
        let rows = rows as f32;
        Some(Size::new(
            w + self.pad_x * 2.0 + self.gutter_w(size),
            rows * line_h + self.pad_y * 2.0,
        ))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if self.disabled {
            return;
        }
        if ctx.phase != EventPhase::Target {
            if let Event::Pointer(PointerEvent::Wheel {
                delta, modifiers, ..
            }) = event
                && matches!(ctx.phase, EventPhase::Bubble)
            {
                self.on_wheel(*delta, *modifiers, ctx);
            }
            return;
        }
        // Color swatches / picker get first chance at presses (and
        // drags while pressed) before normal caret handling.
        match event {
            Event::Pointer(PointerEvent::Down {
                button: PointerButton::Left,
                pos,
                ..
            }) if self.picker_pointer(*pos, ctx.rect, true) => {
                ctx.handled();
                return;
            }
            Event::Pointer(PointerEvent::Move { pos, .. })
                if ctx.state.pressed && self.picker_pointer(*pos, ctx.rect, false) =>
            {
                ctx.handled();
                return;
            }
            _ => {}
        }
        match event {
            Event::Pointer(PointerEvent::Down {
                button: PointerButton::Left,
                pos,
                modifiers,
                ..
            }) => {
                self.begin_session();
                let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
                let size = self.resolved_font_size(&theme);
                let weight = self.font_weight();
                let line_h = self.resolved_line_height(&theme);
                let layout = self.event_layout(ctx);
                let scroll = self.with_state(|s| s.scroll);
                let cx = pos.x - ctx.rect.left() - self.pad_x - self.gutter_w(size) + scroll.x;
                let cy = pos.y - ctx.rect.top() - self.pad_y + scroll.y;
                let ri = Self::row_at_y(line_h, layout.rows.len(), cy);
                let caret = self.caret_at_visual(ctx, &layout, ri, cx, size, weight);
                let extend = modifiers.contains(Modifiers::SHIFT);
                let alt = modifiers.contains(Modifiers::ALT);
                self.handle_click(caret, extend, alt, now_ms());
                self.ensure_caret_visible_ctx(ctx);
                self.bump();
                ctx.request_focus();

                ctx.capture_pointer();
                ctx.handled();
            }
            Event::Pointer(PointerEvent::Move { pos, .. }) => {
                if ctx.state.pressed {
                    let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
                    let size = self.resolved_font_size(&theme);
                    let weight = self.font_weight();
                    let line_h = self.resolved_line_height(&theme);
                    let layout = self.event_layout(ctx);
                    let scroll = self.with_state(|s| s.scroll);
                    let cx = pos.x - ctx.rect.left() - self.pad_x - self.gutter_w(size) + scroll.x;
                    let cy = pos.y - ctx.rect.top() - self.pad_y + scroll.y;
                    let ri = Self::row_at_y(line_h, layout.rows.len(), cy);
                    let caret = self.caret_at_visual(ctx, &layout, ri, cx, size, weight);
                    let alt_drag = self.with_state(|s| s.alt_drag);
                    match alt_drag {
                        Some(idx) => self.with_state(|s| {
                            if let Some(c) = s.carets.get_mut(idx) {
                                c.move_to(caret, true);
                            }
                            s.goal_x = None;
                        }),
                        None => self.set_caret_extend(caret, true),
                    }
                    self.ensure_caret_visible_ctx(ctx);
                    self.bump();
                    ctx.handled();
                } else if let Some(f) = &self.on_hover_offset {
                    let theme = ctx.environment.get::<Theme>().unwrap_or_else(Theme::dark);
                    let size = self.resolved_font_size(&theme);
                    let weight = self.font_weight();
                    let line_h = self.resolved_line_height(&theme);
                    let layout = self.event_layout(ctx);
                    let scroll = self.with_state(|s| s.scroll);
                    let cx = pos.x - ctx.rect.left() - self.pad_x - self.gutter_w(size) + scroll.x;
                    let cy = pos.y - ctx.rect.top() - self.pad_y + scroll.y;
                    let ri = Self::row_at_y(line_h, layout.rows.len(), cy);
                    let caret = self.caret_at_visual(ctx, &layout, ri, cx, size, weight);
                    f(Some(caret));
                }
            }
            Event::Pointer(PointerEvent::Wheel {
                delta, modifiers, ..
            }) => {
                self.on_wheel(*delta, *modifiers, ctx);
            }
            Event::Key(key) => {
                if let Some(f) = &self.on_key_preview
                    && f(self, key)
                {
                    ctx.handled();
                    return;
                }
                if self.on_style_shortcut(key) {
                    self.ensure_caret_visible_ctx(ctx);
                    ctx.handled();
                } else if !self.on_clipboard_key(key, ctx) {
                    self.on_key(key, ctx);
                } else {
                    self.ensure_caret_visible_ctx(ctx);
                    ctx.handled();
                }
            }
            Event::Ime(ime) => {
                self.on_ime(ime);
                ctx.handled();
            }
            _ => {}
        }
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        self.note_focus(ctx.state.focused);
        // Sync the engine from the source document first (cheap
        // no-op when already synced), so externally set styled
        // documents show their spans on the first paint instead of
        // only after the first click/keypress ensures them.
        let source = self.source.clone();
        self.with_state(|s| {
            source.ensure(&mut s.engine);
        });
        let rect = ctx.rect;
        if rect.size.width <= 0.0 || rect.size.height <= 0.0 {
            return;
        }
        let theme = ctx.theme();
        let size = self.resolved_font_size(&theme);
        let weight = self.font_weight();
        let line_h = self.resolved_line_height(&theme);
        if line_h <= 0.0 {
            return;
        }
        let text_color = if self.disabled {
            theme.disabled
        } else {
            self.resolved_text_color(&theme)
        };
        let placeholder_color = if self.disabled {
            theme.disabled
        } else {
            self.resolved_placeholder_color(&theme)
        };
        let background = self.resolved_background(&theme);
        let radius = self.resolved_radius(&theme);

        let gutter = self.gutter_w(size);
        self.with_state(|s| s.viewport = rect.size);

        let width = (rect.size.width - self.pad_x * 2.0 - gutter).max(0.0);
        let layout = self.layout_for(ctx, width, size, weight);
        let total_chars = layout.line_starts.last().copied().unwrap_or(0)
            + layout.lines.last().map(|l| l.chars().count()).unwrap_or(0);
        let rows = layout.rows.len();
        let content_w = if self.soft_wrap {
            width
        } else {
            layout
                .lines
                .iter()
                .map(|line| ctx.text_width_weighted(line, size, weight))
                .fold(0.0f32, f32::max)
        };
        let content_h = rows as f32 * line_h;

        let (caret, anchor, preedit, preedit_cursor) = self.with_state(|s| {
            let main = Self::main_of(s);
            (
                main.offset,
                main.anchor,
                s.preedit.clone(),
                s.preedit_cursor,
            )
        });
        let caret = caret.min(total_chars);
        let selection = anchor.map(|a| (a.min(caret), a.max(caret)));
        let composing = !preedit.is_empty();
        let comp_start = selection.map(|(a, _)| a).unwrap_or(caret);
        let comp_end = selection.map(|(_, b)| b).unwrap_or(caret);
        let caret_row = layout.row_of(comp_start);
        let caret_span = layout.rows.get(caret_row).copied().unwrap_or(RowSpan {
            line: 0,
            start: 0,
            end: 0,
        });
        let caret_col = comp_start
            .saturating_sub(caret_span.start)
            .min(caret_span.end - caret_span.start);
        let caret_hexes = row_hexes(&layout.row_text(&caret_span));
        let base_x = row_prefix_x(ctx, &layout, &caret_span, caret_col, size, weight)
            + swatch_shift_before(&caret_hexes, caret_col);
        let caret_x = if composing {
            let inside = match preedit_cursor {
                Some((cur, _)) => {
                    let mut i = cur.min(preedit.len());
                    while i > 0 && !preedit.is_char_boundary(i) {
                        i -= 1;
                    }
                    ctx.text_width_weighted(&preedit[..i], size, weight)
                }
                None => ctx.text_width_weighted(&preedit, size, weight),
            };
            base_x + inside
        } else {
            base_x
        };
        self.with_state(|s| {
            s.content = Size::new(content_w, content_h);
            s.scroll = clamp_scroll(
                s.scroll,
                content_w,
                content_h,
                rect.size,
                (self.pad_x, self.pad_y),
            );
            apply_ensure_visible(s, self.pad_x, self.pad_y, caret_x, caret_row, line_h);
            if self.soft_wrap {
                s.scroll.x = 0.0;
            }
            s.scroll = clamp_scroll(
                s.scroll,
                content_w,
                content_h,
                rect.size,
                (self.pad_x, self.pad_y),
            );
        });
        let scroll = self.with_state(|s| s.scroll);

        let border = if self.error {
            Some((1.5, sequoia_style::FORM_ERROR))
        } else {
            self.resolved_border(&theme)
        };
        if background.a > 0.0 {
            match border {
                Some((w, color)) => {
                    ctx.bordered_quad(rect, background, radius, w, color);
                }
                None => {
                    ctx.quad(rect, background, radius);
                }
            }
        }

        let ox = rect.left() + self.pad_x + gutter - scroll.x;
        let oy = rect.top() + self.pad_y - scroll.y;
        let baseline_at =
            |row: usize| -> f32 { oy + row as f32 * line_h + line_h * 0.5 + size * 0.35 };
        let top_at = |row: usize| -> f32 { oy + row as f32 * line_h };

        let first_row = ((scroll.y - self.pad_y) / line_h).floor().max(0.0) as usize;
        let last_row = (((scroll.y - self.pad_y + rect.size.height) / line_h)
            .ceil()
            .max(0.0) as usize)
            .min(rows.saturating_sub(1));
        let mut styled_caret_x: Option<f32> = None;

        if ctx.state.focused && self.highlight_current_line && anchor.is_none() {
            let color = self.current_line.unwrap_or(Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: 0.05,
            });
            if color.a > 0.0 && caret_row >= first_row && caret_row <= last_row {
                ctx.quad(
                    Rect::from_xywh(rect.left(), top_at(caret_row), rect.size.width, line_h),
                    color,
                    0.0,
                );
            }
        }

        if let Some(a) = anchor.filter(|_| !composing) {
            let (s0, s1) = (a.min(caret).min(total_chars), a.max(caret).min(total_chars));
            if s1 > s0 {
                for (ri, row) in layout.rows.iter().enumerate() {
                    if ri < first_row || ri > last_row {
                        continue;
                    }
                    if s1 <= row.start || s0 > row.end {
                        continue;
                    }
                    let row_chars = row.end - row.start;
                    let hexes = row_hexes(&layout.row_text(row));
                    let col0 = s0.saturating_sub(row.start).min(row_chars);
                    let x0 = row_prefix_x(ctx, &layout, row, col0, size, weight)
                        + swatch_shift_before(&hexes, col0);
                    let x1 = if s1 > row.end {
                        width.max(x0 + 4.0)
                    } else {
                        let col1 = s1.saturating_sub(row.start).min(row_chars);
                        row_prefix_x(ctx, &layout, row, col1, size, weight)
                            + swatch_shift_before(&hexes, col1)
                    };
                    if x1 > x0 {
                        ctx.quad(
                            Rect::from_xywh(ox + x0, top_at(ri), x1 - x0, line_h),
                            theme.accent_pressed,
                            0.0,
                        );
                    }
                }
            }
        }

        let mut swatch_rects: Vec<(Rect, std::ops::Range<usize>, Color)> = Vec::new();
        let styled_doc = matches!(self.source, DocSource::Styled(_));
        if layout.text.is_empty() && preedit.is_empty() && !self.placeholder.is_empty() {
            for (row, line) in split_lines(&self.placeholder).iter().enumerate() {
                if row < first_row || row > last_row {
                    continue;
                }
                ctx.draw_text_weighted(
                    line,
                    (ox, baseline_at(row)),
                    size,
                    weight,
                    placeholder_color,
                );
            }
        } else {
            for ri in first_row..=last_row.min(rows.saturating_sub(1)) {
                let Some(row) = layout.rows.get(ri) else {
                    continue;
                };
                let line = layout.row_text(row);
                if ri == caret_row && composing && ctx.state.focused {
                    let line_chars = line.chars().count();
                    let end_col = comp_end.saturating_sub(row.start).min(line_chars);
                    let before: String = line.chars().take(caret_col.min(line_chars)).collect();
                    let after: String = line.chars().skip(end_col).collect();
                    let bx = ctx.text_width_weighted(&before, size, weight)
                        + swatch_shift_before(&row_hexes(&line), caret_col);
                    ctx.draw_text_weighted(
                        &before,
                        (ox, baseline_at(ri)),
                        size,
                        weight,
                        text_color,
                    );
                    ctx.draw_text_weighted(
                        &preedit,
                        (ox + bx, baseline_at(ri)),
                        size,
                        weight,
                        text_color,
                    );
                    let pw = ctx.text_width_weighted(&preedit, size, weight);
                    ctx.draw_text_weighted(
                        &after,
                        (ox + bx + pw, baseline_at(ri)),
                        size,
                        weight,
                        text_color,
                    );
                    ctx.quad(
                        Rect::from_xywh(ox + bx, top_at(ri) + line_h - 2.0, pw.max(1.0), 1.5),
                        text_color,
                        0.0,
                    );
                } else if line.is_empty() {
                    continue;
                } else if styled_doc {
                    let row_spans = self.with_state(|s| {
                        let rs = s.engine.to_bytes(row.start);
                        let re = s.engine.to_bytes(row.end);
                        s.engine.styled_buffer().spans_for_line(rs..re)
                    });
                    let row_byte_start = self.with_state(|s| s.engine.to_bytes(row.start));
                    let row_text_str = layout.row_text(row);
                    let wrap_w = if self.soft_wrap {
                        width.max(1.0)
                    } else {
                        1_000_000.0
                    };
                    // Draw in segments split at #hex words, with a
                    // swatch reserved inline before each word, so
                    // following text shifts right instead of the
                    // swatch overlapping neighboring glyphs.
                    let hexes = row_hexes(&row_text_str);
                    let mut x = ox;
                    let mut prev_byte = 0usize;
                    let mut segments: Vec<(usize, usize)> = Vec::new();
                    for hex in &hexes {
                        segments.push((prev_byte, hex.byte_start));
                        prev_byte = hex.byte_end;
                    }
                    segments.push((prev_byte, row_text_str.len()));
                    if ri == caret_row {
                        let full_spans =
                            styled_spans_to_text_spans(&row_text_str, row_byte_start, &row_spans);
                        let para = ctx.shape_rich_full(
                            &full_spans,
                            size,
                            wrap_w,
                            self.wrap_mode,
                            0.0,
                            RichAlign::Left,
                        );
                        styled_caret_x = Some(
                            para.caret_pos(caret_col).x + swatch_shift_before(&hexes, caret_col),
                        );
                    }
                    for (seg_idx, &(seg_start, seg_end)) in segments.iter().enumerate() {
                        let seg = &row_text_str[seg_start..seg_end];
                        let tspans =
                            styled_spans_to_text_spans(seg, row_byte_start + seg_start, &row_spans);
                        let rich = ctx.shape_rich_full(
                            &tspans,
                            size,
                            wrap_w,
                            self.wrap_mode,
                            0.0,
                            RichAlign::Left,
                        );
                        let rich_w = rich.width();
                        ctx.draw_rich(&rich, (x, top_at(ri)), text_color);
                        x += rich_w;
                        if seg_idx < hexes.len() {
                            let hex = &hexes[seg_idx];
                            let rect = Rect::from_xywh(
                                x,
                                top_at(ri) + (line_h - SWATCH_PX) / 2.0,
                                SWATCH_PX,
                                SWATCH_PX,
                            );
                            ctx.quad(
                                Rect::from_xywh(
                                    rect.left() - 1.0,
                                    rect.top() - 1.0,
                                    rect.size.width + 2.0,
                                    rect.size.height + 2.0,
                                ),
                                Color::hex(0x888888),
                                1.0,
                            );
                            ctx.quad(rect, hex.color, 1.0);
                            swatch_rects.push((
                                rect,
                                row_byte_start + hex.byte_start..row_byte_start + hex.byte_end,
                                hex.color,
                            ));
                            x += SWATCH_PX + SWATCH_GAP;
                        }
                    }
                } else {
                    let hexes = row_hexes(&line);
                    if hexes.is_empty() {
                        ctx.draw_text_weighted(
                            &line,
                            (ox, baseline_at(ri)),
                            size,
                            weight,
                            text_color,
                        );
                    } else {
                        let row_byte_start = self.with_state(|s| s.engine.to_bytes(row.start));
                        let mut x = ox;
                        let mut prev_byte = 0usize;
                        for hex in &hexes {
                            let seg = &line[prev_byte..hex.byte_start];
                            ctx.draw_text_weighted(
                                seg,
                                (x, baseline_at(ri)),
                                size,
                                weight,
                                text_color,
                            );
                            x += ctx.text_width_weighted(seg, size, weight);
                            let rect = Rect::from_xywh(
                                x,
                                top_at(ri) + (line_h - SWATCH_PX) / 2.0,
                                SWATCH_PX,
                                SWATCH_PX,
                            );
                            ctx.quad(
                                Rect::from_xywh(
                                    rect.left() - 1.0,
                                    rect.top() - 1.0,
                                    rect.size.width + 2.0,
                                    rect.size.height + 2.0,
                                ),
                                Color::hex(0x888888),
                                1.0,
                            );
                            ctx.quad(rect, hex.color, 1.0);
                            swatch_rects.push((
                                rect,
                                row_byte_start + hex.byte_start..row_byte_start + hex.byte_end,
                                hex.color,
                            ));
                            x += SWATCH_PX + SWATCH_GAP;
                            prev_byte = hex.byte_end;
                        }
                        ctx.draw_text_weighted(
                            &line[prev_byte..],
                            (x, baseline_at(ri)),
                            size,
                            weight,
                            text_color,
                        );
                    }
                }
            }
        }

        self.with_state(|s| s.swatches = swatch_rects);

        // The open picker paints on top of everything.
        if !self.disabled {
            // An unfocused area never shows the picker (focus loss
            // clears it in note_focus; this also covers paints that
            // happen without a focus transition being observed).
            let focused = ctx.state.focused;
            if !focused {
                self.with_state(|s| s.picker = None);
            }
            if focused && let Some(picker) = self.with_state(|s| s.picker.clone()) {
                let panel = picker.panel;
                let border = Rect::from_xywh(
                    panel.left() - 1.0,
                    panel.top() - 1.0,
                    panel.size.width + 2.0,
                    panel.size.height + 2.0,
                );
                ctx.quad(border, Color::hex(0x666666), 4.0);
                ctx.quad(panel, Color::hex(0x2B2B2B), 4.0);
                let current = hsv_to_rgb(picker.hue_deg, picker.sat, picker.val);
                let (cr, cg, cb) = current.to_rgb8();
                ctx.draw_text_weighted(
                    &format!("#{cr:02X}{cg:02X}{cb:02X}"),
                    (panel.left() + 12.0, panel.top() + 20.0),
                    12.0,
                    weight,
                    Color::WHITE,
                );
                let preview = Rect::from_xywh(panel.right() - 36.0, panel.top() + 8.0, 24.0, 14.0);
                ctx.quad(preview, current, 2.0);
                // Saturation/value grid.
                let cols = 26usize;
                let rows_n = 13usize;
                let cw = picker.sv.size.width / cols as f32;
                let ch = picker.sv.size.height / rows_n as f32;
                for iy in 0..rows_n {
                    for ix in 0..cols {
                        let s = ix as f32 / (cols - 1) as f32;
                        let v = 1.0 - iy as f32 / (rows_n - 1) as f32;
                        ctx.quad(
                            Rect::from_xywh(
                                picker.sv.left() + ix as f32 * cw,
                                picker.sv.top() + iy as f32 * ch,
                                cw + 0.5,
                                ch + 0.5,
                            ),
                            hsv_to_rgb(picker.hue_deg, s, v),
                            0.0,
                        );
                    }
                }
                // Hue strip.
                let hw = picker.hue_rect.size.width / cols as f32;
                for ix in 0..cols {
                    ctx.quad(
                        Rect::from_xywh(
                            picker.hue_rect.left() + ix as f32 * hw,
                            picker.hue_rect.top(),
                            hw + 0.5,
                            picker.hue_rect.size.height,
                        ),
                        hsv_to_rgb(ix as f32 / (cols - 1) as f32 * 360.0, 1.0, 1.0),
                        0.0,
                    );
                }
                // Current SV marker.
                let mx = picker.sv.left() + picker.sat * picker.sv.size.width;
                let my = picker.sv.top() + (1.0 - picker.val) * picker.sv.size.height;
                ctx.quad(
                    Rect::from_xywh(mx - 4.0, my - 4.0, 8.0, 8.0),
                    Color::WHITE,
                    4.0,
                );
                ctx.quad(
                    Rect::from_xywh(mx - 2.0, my - 2.0, 4.0, 4.0),
                    Color::BLACK,
                    2.0,
                );
            }
        }

        if gutter > 0.0 {
            let gutter_bg = self.gutter_bg.unwrap_or(if background.a >= 1.0 {
                theme.background
            } else {
                Color::rgba(1.0, 1.0, 1.0, 0.03)
            });
            ctx.quad(
                Rect::from_xywh(rect.left(), rect.top(), gutter, rect.size.height),
                gutter_bg,
                0.0,
            );
            ctx.quad(
                Rect::from_xywh(
                    rect.left() + gutter - 1.0,
                    rect.top(),
                    1.0,
                    rect.size.height,
                ),
                theme.border,
                0.0,
            );
            ctx.push_clip(Rect::from_xywh(
                rect.left(),
                rect.top(),
                gutter,
                rect.size.height,
            ));
            let number_color = self.gutter_color.unwrap_or(theme.text_secondary);
            let mut last_line = usize::MAX;
            for (ri, row) in layout.rows.iter().enumerate() {
                if ri < first_row || ri > last_row || row.line == last_line {
                    continue;
                }
                last_line = row.line;
                let label = (row.line + 1).to_string();
                let w = ctx.text_width_weighted(&label, size, weight);
                ctx.draw_text_weighted(
                    &label,
                    (rect.left() + gutter - 8.0 - w, baseline_at(ri)),
                    size,
                    weight,
                    number_color,
                );
            }
            ctx.pop_clip();
        }
        let caret_x = if composing {
            caret_x
        } else {
            styled_caret_x.unwrap_or(caret_x)
        };
        let caret_rect = ctx
            .state
            .focused
            .then(|| {
                let top = baseline_at(caret_row) - (line_h * 0.5 + size * 0.35);
                Rect::from_xywh(ox + caret_x, top, CARET_W, line_h)
            })
            .filter(|_| !self.disabled);
        self.with_state(|s| s.caret_rect = caret_rect);
        if let Some(r) = caret_rect {
            ctx.quad(r, text_color, 0.0);
        }
        // Notify after `caret_rect` is stored so handlers can read a
        // fresh rect through the handle (popup anchoring).
        self.notify_caret_change();
    }
}

impl TextArea {
    fn on_wheel(&self, delta: Vec2, modifiers: Modifiers, ctx: &mut EventCtx) {
        let (mut dx, mut dy) = (delta.x, delta.y);
        if modifiers.contains(Modifiers::SHIFT) {
            std::mem::swap(&mut dx, &mut dy);
        }
        let (cur, viewport, content) = self.with_state(|s| (s.scroll, s.viewport, s.content));
        let next = clamp_scroll(
            Vec2::new(cur.x - dx, cur.y - dy),
            content.width,
            content.height,
            viewport,
            self.pad(),
        );
        if next != cur {
            self.with_state(|s| s.scroll = next);
            if let Some(f) = &self.on_scroll {
                f(next);
            }
            self.bump();
            ctx.handled();
        }
    }
}

fn sanitize_margin(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars_of(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn find_hex_colors_scans_words() {
        let found = find_hex_colors("a #FF0000 b #0F0 c #12345 d e#FFF f #GGGGGG g #AABBCCx h");
        let ranges: Vec<(usize, usize)> = found.iter().map(|(r, _)| (r.start, r.end)).collect();
        assert_eq!(ranges, vec![(2, 9), (12, 16)]);
        assert_eq!(found[0].1, Color::hex(0xFF0000));
        assert_eq!(found[1].1, Color::hex(0x00FF00));
        assert!(find_hex_colors("no colors").is_empty());
    }

    #[test]
    fn swatch_shift_counts_hexes_before_col() {
        let hexes = row_hexes("background-color: #2C1D1D;");
        assert_eq!(hexes.len(), 1);
        assert_eq!(hexes[0].start_col, 18);
        assert_eq!(hexes[0].byte_end - hexes[0].byte_start, 7);
        // No shift before the swatch, full swatch+gap from its start on.
        assert_eq!(swatch_shift_before(&hexes, 0), 0.0);
        assert_eq!(swatch_shift_before(&hexes, 17), 0.0);
        assert_eq!(swatch_shift_before(&hexes, 18), SWATCH_PX + SWATCH_GAP);
        assert_eq!(swatch_shift_before(&hexes, 25), SWATCH_PX + SWATCH_GAP);
    }

    #[test]
    fn hsv_roundtrip() {
        for hex in [
            0xFF0000u32,
            0x00FF00,
            0x0000FF,
            0x111111,
            0xAABBCC,
            0x000000,
            0xFFFFFF,
        ] {
            let (h, s, v) = rgb_to_hsv(Color::hex(hex));
            assert_eq!(hsv_to_rgb(h, s, v), Color::hex(hex), "hex {hex:06X}");
        }
    }

    #[test]
    fn line_starts_cover_empty_and_trailing_newline() {
        assert_eq!(line_starts(&chars_of("")), vec![0]);
        assert_eq!(line_starts(&chars_of("ab")), vec![0]);
        assert_eq!(line_starts(&chars_of("a\nb")), vec![0, 2]);
        assert_eq!(line_starts(&chars_of("a\n")), vec![0, 2]);
        assert_eq!(line_starts(&chars_of("\n")), vec![0, 1]);
    }

    #[test]
    fn caret_roundtrips_through_line_col() {
        let text = "ab\ncde\n\nf";
        let chars = chars_of(text);
        let starts = line_starts(&chars);
        assert_eq!(starts.len(), 4);
        for caret in 0..=chars.len() {
            let (line, col) = line_col_of(&chars, &starts, caret);
            assert_eq!(caret_of_line_col(&chars, &starts, line, col), caret);
        }
        assert_eq!(line_col_of(&chars, &starts, 0), (0, 0));
        assert_eq!(line_col_of(&chars, &starts, 2), (0, 2));
        assert_eq!(line_col_of(&chars, &starts, 3), (1, 0));
        assert_eq!(line_col_of(&chars, &starts, 7), (2, 0));
        assert_eq!(line_col_of(&chars, &starts, 8), (3, 0));
    }

    #[test]
    fn sanitize_multiline_normalizes_newlines() {
        assert_eq!(sanitize_multiline("a\r\nb\rc"), "a\nb\nc");
        assert_eq!(sanitize_multiline("a\x01b\tc"), "ab\tc");
    }

    #[test]
    fn handle_replace_range_commits_and_moves_caret() {
        let doc = Signal::new(StyledDoc {
            text: "Pos.x = 1;".to_string(),
            spans: Vec::new(),
        });
        let area = TextArea::new_styled(doc.clone());
        let handle = area.handle();
        handle.set_caret(5); // right after `x`
        assert_eq!(handle.caret(), 5);
        let caret = handle.replace_range(4, 5, "speed");
        assert_eq!(caret, 9);
        assert_eq!(handle.caret(), 9);
        assert_eq!(doc.get_untracked().text, "Pos.speed = 1;");
    }

    #[test]
    fn caret_change_fires_once_per_offset() {
        let seen: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded = seen.clone();
        let doc = Signal::new(StyledDoc {
            text: "abc".to_string(),
            spans: Vec::new(),
        });
        let area = TextArea::new_styled(doc)
            .on_caret_change(move |_area, caret| recorded.borrow_mut().push(caret));
        area.set_caret(2);
        area.set_caret(2);
        area.set_caret(3);
        assert_eq!(*seen.borrow(), vec![2, 3]);
    }

    #[test]
    fn leading_indent_counts_spaces_and_tabs() {
        assert_eq!(leading_indent_len("    foo"), 4);
        assert_eq!(leading_indent_len("\t\tfoo"), 2);
        assert_eq!(leading_indent_len("foo"), 0);
    }
}
