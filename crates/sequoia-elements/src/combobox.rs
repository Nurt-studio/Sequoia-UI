use std::rc::Rc;

use sequoia_reactive::Signal;
use sequoia_view::{AnyView, Column, Row, Unit, View, when};

use crate::button::Button;
use crate::text_field::TextField;

/// Options matching `query`, at most `max`, with their original indices.
///
/// Matching is case-insensitive substring; an empty query lists the first
/// `max` options. The query itself is never trimmed so typing spaces keeps
/// filtering by them.
pub fn filter_options<'a>(options: &'a [String], query: &str, max: usize) -> Vec<(usize, &'a str)> {
    let needle = query.to_lowercase();
    options
        .iter()
        .enumerate()
        .filter(|(_, option)| needle.is_empty() || option.to_lowercase().contains(&needle))
        .take(max)
        .map(|(index, option)| (index, option.as_str()))
        .collect()
}

/// Text field with a filtered suggestion list.
///
/// The bound signal is the text value; picking a suggestion writes it back
/// and closes the list.
pub struct Combobox {
    value: Signal<String>,
    options: Vec<String>,
    open: Signal<bool>,
    max_visible: usize,
    placeholder: String,
    on_select: Option<Rc<dyn Fn(usize, String)>>,
}

impl Combobox {
    pub fn new(
        options: impl IntoIterator<Item = impl Into<String>>,
        value: Signal<String>,
    ) -> Self {
        Self {
            value,
            options: options.into_iter().map(Into::into).collect(),
            open: Signal::new(false),
            max_visible: 8,
            placeholder: String::new(),
            on_select: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn max_visible(mut self, max: usize) -> Self {
        self.max_visible = max.max(1);
        self
    }

    pub fn on_select(mut self, f: impl Fn(usize, String) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    pub fn open_signal(&self) -> Signal<bool> {
        self.open.clone()
    }

    /// Selects an option by index, writing its label into the field.
    pub fn select(&self, index: usize) {
        if let Some(label) = self.options.get(index).cloned() {
            self.choose(index, label);
        }
    }

    pub fn matches(&self) -> Vec<(usize, String)> {
        let query = self.value.get_untracked();
        filter_options(&self.options, &query, self.max_visible)
            .into_iter()
            .map(|(index, option)| (index, option.to_string()))
            .collect()
    }

    fn choose(&self, index: usize, label: String) {
        self.value.set(label.clone());
        self.open.set(false);
        if let Some(f) = &self.on_select {
            f(index, label);
        }
    }
}

impl View for Combobox {
    fn body(&self) -> impl View + 'static {
        Unit
    }

    fn children_override(&self) -> Option<Vec<AnyView>> {
        let visible = self.open.get();
        let field = TextField::new(self.value.clone()).placeholder(self.placeholder.clone());
        let toggle = {
            let open = self.open.clone();
            Button::new(if visible { "\u{25b2}" } else { "\u{25bc}" })
                .on_click(move || open.update(|o| *o = !*o))
        };

        let mut list = Column::new();
        for (index, label) in self.matches() {
            let (open, value, on_select) = (
                self.open.clone(),
                self.value.clone(),
                self.on_select.clone(),
            );
            let picked = label.clone();
            list = list.child(Button::new(label).on_click(move || {
                value.set(picked.clone());
                open.set(false);
                if let Some(f) = &on_select {
                    f(index, picked.clone());
                }
            }));
        }

        Some(vec![AnyView::new(
            Column::new()
                .gap(4.0)
                .child(Row::new().gap(4.0).child(field).child(toggle))
                .child(when(self.open.clone(), list)),
        )])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<String> {
        ["Apple", "Banana", "apricot", "Cherry"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn filters_case_insensitively_by_substring() {
        let all = options();
        let found = filter_options(&all, "ap", 8);
        assert_eq!(found, vec![(0, "Apple"), (2, "apricot")]);
    }

    #[test]
    fn empty_query_lists_the_head_and_max_caps() {
        assert_eq!(filter_options(&options(), "", 2).len(), 2);
        assert_eq!(filter_options(&options(), "a", 1).len(), 1);
        assert!(filter_options(&options(), "zzz", 8).is_empty());
    }

    #[test]
    fn choose_updates_value_and_closes() {
        let value = Signal::new("Apple".to_string());
        let combo = Combobox::new(options(), value.clone());
        combo.open.set(true);
        combo.select(2);
        assert_eq!(value.get_untracked(), "apricot");
        assert!(!combo.open.get_untracked());
    }
}
