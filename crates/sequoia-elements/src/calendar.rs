use std::rc::Rc;

use sequoia_core::{Color, Length, Point, Rect, Size};
use sequoia_input::{CursorIcon, Event, EventPhase, Key, PointerButton, PointerEvent};
use sequoia_layout::{LayoutCtx, LayoutStyle};
use sequoia_reactive::Signal;
use sequoia_view::{Accessible, AccessibleRole, EventCtx, FontWeight, PaintCtx, Unit, View};

/// Month names used by the calendar header.
pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Weekday column labels, Monday first.
pub const WEEKDAYS: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

const HEADER_H: f32 = 30.0;
const WEEKDAY_H: f32 = 18.0;
const CELL: f32 = 30.0;
const PAD: f32 = 6.0;
const ROWS: usize = 6;

/// A calendar date `(year, month, day)`.
pub type Date = (i32, u32, u32);

/// Gregorian leap year.
pub fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Days in a 1-based month.
pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Weekday of a date, Monday = 0 .. Sunday = 6.
pub fn weekday_of(year: i32, month: u32, day: u32) -> u32 {
    // Sakamoto's algorithm, then rotate Sunday-first to Monday-first.
    let table = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let w =
        (y + y / 4 - y / 100 + y / 400 + table[(month.clamp(1, 12) - 1) as usize] + day as i32) % 7;
    ((w + 6) % 7) as u32
}

/// 42 cells (6 weeks) of a month grid, Monday first; `None` outside the month.
pub fn month_cells(year: i32, month: u32) -> Vec<Option<u32>> {
    let mut cells = vec![None; 7 * ROWS];
    let first = weekday_of(year, month, 1) as usize;
    for day in 1..=days_in_month(year, month) {
        let index = first + day as usize - 1;
        if index < cells.len() {
            cells[index] = Some(day);
        }
    }
    cells
}

/// `(year, month)` one month before the given one.
pub fn prev_month(year: i32, month: u32) -> (i32, u32) {
    if month <= 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    }
}

/// `(year, month)` one month after the given one.
pub fn next_month(year: i32, month: u32) -> (i32, u32) {
    if month >= 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    }
}

/// `YYYY-MM-DD`.
pub fn format_iso(date: Date) -> String {
    format!("{:04}-{:02}-{:02}", date.0, date.1, date.2)
}

/// `Month D, YYYY`.
pub fn format_long(date: Date) -> String {
    let month = MONTHS[(date.1.clamp(1, 12) - 1) as usize];
    format!("{month} {}, {}", date.2, date.0)
}

/// Moves a date by whole days, crossing months and years.
pub fn add_days(date: Date, delta: i32) -> Date {
    let (mut y, mut m) = (date.0, date.1);
    let mut d = date.2 as i32;
    let mut left = delta;
    while left > 0 {
        let max = days_in_month(y, m) as i32;
        if d + left <= max {
            d += left;
            left = 0;
        } else {
            left -= max - d + 1;
            d = 1;
            (y, m) = next_month(y, m);
        }
    }
    while left < 0 {
        if d + left >= 1 {
            d += left;
            left = 0;
        } else {
            left += d;
            (y, m) = prev_month(y, m);
            d = days_in_month(y, m) as i32;
        }
    }
    (y, m, d as u32)
}

/// Geometry of the calendar grid inside a rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalendarGeometry {
    pub header: Rect,
    pub prev: Rect,
    pub next: Rect,
    pub weekdays: Rect,
    pub grid: Rect,
    pub cell_w: f32,
    pub cell_h: f32,
}

impl CalendarGeometry {
    pub fn new(rect: Rect) -> Self {
        let inner = Rect::from_xywh(
            rect.left() + PAD,
            rect.top() + PAD,
            (rect.size.width - PAD * 2.0).max(0.0),
            (rect.size.height - PAD * 2.0).max(0.0),
        );
        let cell_w = inner.size.width / 7.0;
        let header = Rect::from_xywh(inner.left(), inner.top(), inner.size.width, HEADER_H);
        let button = HEADER_H - 8.0;
        let prev = Rect::from_xywh(header.left(), header.top() + 4.0, button, button);
        let next = Rect::from_xywh(header.right() - button, header.top() + 4.0, button, button);
        let weekdays = Rect::from_xywh(inner.left(), header.bottom(), inner.size.width, WEEKDAY_H);
        let grid = Rect::from_xywh(
            inner.left(),
            weekdays.bottom(),
            inner.size.width,
            (inner.bottom() - weekdays.bottom()).max(0.0),
        );
        let cell_h = grid.size.height / ROWS as f32;
        Self {
            header,
            prev,
            next,
            weekdays,
            grid,
            cell_w,
            cell_h,
        }
    }

    pub fn cell_rect(&self, index: usize) -> Rect {
        let row = index / 7;
        let col = index % 7;
        Rect::from_xywh(
            self.grid.left() + col as f32 * self.cell_w,
            self.grid.top() + row as f32 * self.cell_h,
            self.cell_w,
            self.cell_h,
        )
    }

    /// Cell index (0..42) under a point.
    pub fn cell_at(&self, pos: Point) -> Option<usize> {
        if !self.grid.contains(pos) || self.cell_w <= 0.0 || self.cell_h <= 0.0 {
            return None;
        }
        let col = ((pos.x - self.grid.left()) / self.cell_w) as usize;
        let row = ((pos.y - self.grid.top()) / self.cell_h) as usize;
        (row < ROWS && col < 7).then_some(row * 7 + col)
    }
}

/// Month grid with a selected day, used directly or inside a date picker.
pub struct Calendar {
    visible: Signal<(i32, u32)>,
    selected: Signal<Option<Date>>,
    today: Option<Date>,
    on_select: Option<Rc<dyn Fn(Date)>>,
    font_size: Option<f32>,
}

impl Calendar {
    /// Calendar showing the month of `selected`, if any.
    pub fn new(selected: Signal<Option<Date>>) -> Self {
        let month = selected
            .get_untracked()
            .map(|(y, m, _)| (y, m))
            .unwrap_or((2026, 1));
        Self {
            visible: Signal::new(month),
            selected,
            today: None,
            on_select: None,
            font_size: None,
        }
    }

    /// Highlights the given date as today.
    pub fn today(mut self, date: Date) -> Self {
        self.today = Some(date);
        self
    }

    pub fn on_select(mut self, f: impl Fn(Date) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn visible_month(&self) -> (i32, u32) {
        self.visible.get_untracked()
    }

    fn show(&self, year: i32, month: u32) {
        let year = year.clamp(1, 9999);
        let month = month.clamp(1, 12);
        if self.visible.get_untracked() != (year, month) {
            self.visible.set((year, month));
        }
    }

    fn select(&self, date: Date) {
        self.selected.set(Some(date));
        if let Some(f) = &self.on_select {
            f(date);
        }
    }

    fn shift_selected(&self, days: i32) {
        let base = self.selected.get_untracked().unwrap_or_else(|| {
            let (y, m) = self.visible.get_untracked();
            (y, m, 1)
        });
        let next = add_days(base, days);
        self.show(next.0, next.1);
        self.select(next);
    }
}

impl View for Calendar {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn is_leaf(&self) -> bool {
        true
    }

    fn focusable(&self) -> bool {
        true
    }

    fn has_visual_state(&self) -> bool {
        true
    }

    fn cursor_icon(&self, _state: sequoia_style::VisualState) -> CursorIcon {
        CursorIcon::Pointer
    }

    fn keyed_children(&self) -> Option<Vec<(u64, sequoia_view::AnyView)>> {
        let _ = self.visible.get();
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

    fn intrinsic_size(&self, _ctx: &mut LayoutCtx) -> Option<Size> {
        Some(Size::new(
            7.0 * CELL + PAD * 2.0,
            HEADER_H + WEEKDAY_H + ROWS as f32 * CELL + PAD * 2.0,
        ))
    }

    fn on_event(&self, event: &Event, ctx: &mut EventCtx) {
        if ctx.phase != EventPhase::Target {
            return;
        }
        let geometry = CalendarGeometry::new(ctx.rect);
        match event {
            Event::Pointer(PointerEvent::Up {
                button: PointerButton::Left,
                pos,
                ..
            }) => {
                if !(ctx.state.pressed && ctx.hover_self) {
                    return;
                }
                if geometry.prev.contains(*pos) {
                    let (y, m) = self.visible.get_untracked();
                    let (y, m) = prev_month(y, m);
                    self.show(y, m);
                } else if geometry.next.contains(*pos) {
                    let (y, m) = self.visible.get_untracked();
                    let (y, m) = next_month(y, m);
                    self.show(y, m);
                } else if let Some(index) = geometry.cell_at(*pos) {
                    let (y, m) = self.visible.get_untracked();
                    if let Some(day) = month_cells(y, m).get(index).copied().flatten() {
                        self.select((y, m, day));
                    }
                }
                ctx.request_focus();
                ctx.handled();
            }
            Event::Key(key) if ctx.state.focused => {
                match key.key {
                    Key::ARROW_LEFT => self.shift_selected(-1),
                    Key::ARROW_RIGHT => self.shift_selected(1),
                    Key::ARROW_UP => self.shift_selected(-7),
                    Key::ARROW_DOWN => self.shift_selected(7),
                    Key::PAGE_UP => {
                        let (y, m) = self.visible.get_untracked();
                        let (y, m) = prev_month(y, m);
                        self.show(y, m);
                    }
                    Key::PAGE_DOWN => {
                        let (y, m) = self.visible.get_untracked();
                        let (y, m) = next_month(y, m);
                        self.show(y, m);
                    }
                    _ => return,
                }
                ctx.handled();
            }
            _ => {}
        }
    }

    fn accessibility(&self) -> Option<Accessible> {
        let (y, m) = self.visible.get_untracked();
        let value = self
            .selected
            .get_untracked()
            .map(format_iso)
            .unwrap_or_default();
        Some(
            Accessible::new(
                AccessibleRole::Group,
                format!("{} {y}", MONTHS[(m - 1) as usize]),
            )
            .value(value),
        )
    }

    fn paint_self(&self, ctx: &mut PaintCtx) {
        let theme = ctx.theme();
        let size = self.font_size.unwrap_or(theme.font_size);
        let geometry = CalendarGeometry::new(ctx.rect);
        if ctx.rect.is_empty() {
            return;
        }
        ctx.bordered_quad(
            ctx.rect,
            theme.surface,
            theme.radius + 2.0,
            1.0,
            theme.border,
        );

        let (year, month) = self.visible.get_untracked();
        let selected = self.selected.get_untracked();

        let title = format!("{} {year}", MONTHS[(month - 1) as usize]);
        let title_w = ctx.text_width_weighted(&title, size, FontWeight::MEDIUM);
        let baseline = geometry.header.top() + geometry.header.size.height * 0.5 + size * 0.35;
        ctx.draw_text_weighted(
            &title,
            (
                geometry.header.left() + (geometry.header.size.width - title_w) * 0.5,
                baseline,
            ),
            size,
            FontWeight::MEDIUM,
            theme.text,
        );
        for (rect, glyph) in [(geometry.prev, "\u{2039}"), (geometry.next, "\u{203a}")] {
            let w = ctx.text_width(glyph, size);
            ctx.draw_text(
                glyph,
                (rect.left() + (rect.size.width - w) * 0.5, baseline),
                size,
                theme.text_secondary,
            );
        }

        for (index, label) in WEEKDAYS.iter().enumerate() {
            let w = ctx.text_width(label, size * 0.85);
            ctx.draw_text(
                label,
                (
                    geometry.grid.left()
                        + index as f32 * geometry.cell_w
                        + (geometry.cell_w - w) * 0.5,
                    geometry.weekdays.bottom() - 4.0,
                ),
                size * 0.85,
                theme.text_secondary,
            );
        }

        let cells = month_cells(year, month);
        for (index, day) in cells.iter().enumerate() {
            let Some(day) = day else { continue };
            let rect = geometry.cell_rect(index);
            let date = (year, month, *day);
            let is_selected = selected == Some(date);
            let is_today = self.today == Some(date);
            let disk = Rect::from_xywh(
                rect.left() + (rect.size.width - CELL * 0.8) * 0.5,
                rect.top() + (rect.size.height - CELL * 0.8) * 0.5,
                CELL * 0.8,
                CELL * 0.8,
            );
            if is_selected {
                ctx.disk(disk.center(), CELL * 0.4, theme.accent);
            } else if is_today {
                ctx.bordered_quad(disk, Color::TRANSPARENT, CELL * 0.4, 1.0, theme.accent);
            }
            let label = day.to_string();
            let w = ctx.text_width(&label, size);
            let color = if is_selected {
                theme.background
            } else {
                theme.text
            };
            ctx.draw_text(
                &label,
                (
                    rect.left() + (rect.size.width - w) * 0.5,
                    rect.top() + rect.size.height * 0.5 + size * 0.35,
                ),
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
    fn leap_years_follow_gregorian_rules() {
        assert!(is_leap(2024));
        assert!(!is_leap(2025));
        assert!(!is_leap(1900));
        assert!(is_leap(2000));
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2025, 2), 28);
        assert_eq!(days_in_month(2025, 4), 30);
        assert_eq!(days_in_month(2025, 13), 0);
    }

    #[test]
    fn weekday_is_monday_first() {
        // 2026-12-10 is a Thursday.
        assert_eq!(weekday_of(2026, 12, 10), 3);
        // 2026-12-07 is a Monday.
        assert_eq!(weekday_of(2026, 12, 7), 0);
        assert_eq!(weekday_of(2026, 12, 13), 6);
    }

    #[test]
    fn month_grid_starts_on_the_first_weekday() {
        let cells = month_cells(2026, 12);
        assert_eq!(cells.len(), 42);
        let first = weekday_of(2026, 12, 1) as usize;
        assert_eq!(cells[first], Some(1));
        assert_eq!(cells[first + 30], Some(31));
        assert_eq!(cells[first + 31], None);
    }

    #[test]
    fn month_stepping_wraps_years() {
        assert_eq!(prev_month(2026, 1), (2025, 12));
        assert_eq!(next_month(2026, 12), (2027, 1));
        assert_eq!(prev_month(2026, 6), (2026, 5));
    }

    #[test]
    fn add_days_crosses_boundaries() {
        assert_eq!(add_days((2026, 12, 31), 1), (2027, 1, 1));
        assert_eq!(add_days((2026, 1, 1), -1), (2025, 12, 31));
        assert_eq!(add_days((2024, 2, 28), 1), (2024, 2, 29));
        assert_eq!(add_days((2024, 2, 29), 1), (2024, 3, 1));
        assert_eq!(add_days((2026, 6, 15), 0), (2026, 6, 15));
    }

    #[test]
    fn geometry_maps_points_to_cells() {
        let geometry = CalendarGeometry::new(Rect::from_xywh(
            0.0,
            0.0,
            7.0 * CELL + PAD * 2.0,
            HEADER_H + WEEKDAY_H + ROWS as f32 * CELL + PAD * 2.0,
        ));
        let first = geometry.cell_rect(0);
        assert_eq!(
            geometry.cell_at(Point::new(first.left() + 1.0, first.top() + 1.0)),
            Some(0)
        );
        let last = geometry.cell_rect(41);
        assert_eq!(
            geometry.cell_at(Point::new(last.right() - 1.0, last.bottom() - 1.0)),
            Some(41)
        );
        assert_eq!(geometry.cell_at(Point::new(0.0, 0.0)), None, "header");
        assert_eq!(geometry.cell_at(Point::new(-5.0, -5.0)), None);
    }

    #[test]
    fn formats_are_iso_and_long() {
        assert_eq!(format_iso((2026, 3, 5)), "2026-03-05");
        assert_eq!(format_long((2026, 3, 5)), "March 5, 2026");
    }
}
