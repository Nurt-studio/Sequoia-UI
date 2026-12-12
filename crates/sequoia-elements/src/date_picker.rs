use sequoia_reactive::Signal;
use sequoia_view::{AnyView, Column, Unit, View, when};

use crate::button::Button;
use crate::calendar::{Calendar, Date, format_long};

/// Button showing a date; clicking it opens a calendar below.
///
/// The popup closes after a day is chosen and writes the value back into the
/// bound signal.
pub struct DatePicker {
    value: Signal<Option<Date>>,
    open: Signal<bool>,
    placeholder: String,
    today: Option<Date>,
}

impl DatePicker {
    pub fn new(value: Signal<Option<Date>>) -> Self {
        Self {
            value,
            open: Signal::new(false),
            placeholder: "Select date".to_string(),
            today: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Highlights the given date as today in the calendar.
    pub fn today(mut self, date: Date) -> Self {
        self.today = Some(date);
        self
    }

    pub fn open_signal(&self) -> Signal<bool> {
        self.open.clone()
    }

    pub fn is_open(&self) -> bool {
        self.open.get_untracked()
    }

    pub fn open(&self) {
        self.open.set(true);
    }

    pub fn close(&self) {
        self.open.set(false);
    }

    pub fn value(&self) -> Option<Date> {
        self.value.get_untracked()
    }

    fn label(&self) -> String {
        self.value
            .get()
            .map(format_long)
            .unwrap_or_else(|| self.placeholder.clone())
    }
}

impl View for DatePicker {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn children_override(&self) -> Option<Vec<AnyView>> {
        let open = self.open.clone();
        let toggle = {
            let open = open.clone();
            Button::new(self.label()).on_click(move || open.update(|o| *o = !*o))
        };

        let mut calendar = Calendar::new(self.value.clone());
        if let Some(today) = self.today {
            calendar = calendar.today(today);
        }
        let value = self.value.clone();
        let close = open.clone();
        let calendar = calendar.on_select(move |date| {
            value.set(Some(date));
            close.set(false);
        });

        Some(vec![AnyView::new(
            Column::new()
                .gap(4.0)
                .child(toggle)
                .child(when(open, calendar)),
        )])
    }
}
