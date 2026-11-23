//! Drag and drop: a small task board.
//!
//! Drag a card onto another column or inside a column to reorder it. A column
//! highlights while a card hovers it, and the dragged card follows the pointer
//! in a preview overlay. Escape cancels the drag.
//!
//! Run with:
//!     cargo run --example drag_and_drop -p sequoia-ui

use sequoia_ui::prelude::*;

#[derive(Clone, PartialEq)]
struct Card {
    id: u64,
    title: &'static str,
}

fn card_view(card: Card) -> impl View + 'static {
    let title = card.title;
    Draggable::new(
        Container::new()
            .child(Text::new(title).size(14.0))
            .padding_xy(12.0, 8.0)
            .background(Color::hex(0x3B3B3B))
            .radius(6.0)
            .fill_width(),
        card.id,
    )
    .preview(
        Container::new()
            .child(Text::new(title).size(14.0))
            .padding_xy(12.0, 8.0)
            .background(Color::hex(0x3584E4))
            .radius(6.0),
    )
    .width(210.0)
    .height(40.0)
}

fn column(
    title: &'static str,
    index: usize,
    columns: Vec<Signal<Vec<Card>>>,
    status: Signal<&'static str>,
) -> impl View + 'static {
    let cards = columns[index].clone();
    let over = Signal::new(false);
    let background = over.map_live(|over| {
        if *over {
            Color::hex(0x2C4256)
        } else {
            Color::hex(0x242424)
        }
    });

    let enter_status = status.clone();
    let leave_status = status.clone();
    let drop_columns = columns.clone();

    let list = List::new({
        let cards = cards.clone();
        move || cards.get().clone()
    })
    .key(|card: &Card| card.id)
    .item(|card: &Card| card_view(card.clone()));

    let sink = Droppable::new(
        Container::new()
            .child(list)
            .padding(6.0)
            .fill_width()
            .fill_height()
            .background(background)
            .radius(8.0),
        move |id: u64, pos: DropPosition| {
            let card = drop_columns.iter().find_map(|column| {
                let mut cards = column.get();
                let from = cards.iter().position(|card: &Card| card.id == id)?;
                Some(cards.remove(from))
            });
            if let Some(card) = card {
                let mut cards = columns[index].get();
                let slot = pos
                    .insertion_index(cards.len() + 1, Axis::Vertical)
                    .min(cards.len());
                cards.insert(slot, card);
                columns[index].set(cards);
            }
        },
    )
    .highlight(over)
    .on_enter(move || enter_status.set(title))
    .on_leave(move || leave_status.set("Drop a card on a column"))
    .width(230.0)
    .height(380.0);

    Column::new()
        .gap(8.0)
        .child(Text::new(title).size(15.0).bold())
        .child(sink)
}

fn main() {
    let columns = vec![
        Signal::new(vec![
            Card {
                id: 1,
                title: "Write the spec",
            },
            Card {
                id: 2,
                title: "Review the API",
            },
        ]),
        Signal::new(vec![Card {
            id: 3,
            title: "Implement drag and drop",
        }]),
        Signal::new(vec![]),
    ];
    let status = Signal::new("Drop a card on a column");

    let board = Row::new()
        .gap(16.0)
        .child(column("Todo", 0, columns.clone(), status.clone()))
        .child(column("Doing", 1, columns.clone(), status.clone()))
        .child(column("Done", 2, columns, status.clone()));

    let root = Column::new()
        .fill_size()
        .gap(12.0)
        .padding(20.0)
        .child(
            Text::new("Drag cards between columns, or drop inside one to reorder")
                .size(18.0)
                .bold(),
        )
        .child(Text::with(move || status.get().to_string()).size(13.0))
        .child(board);

    App::new()
        .title("Drag and drop")
        .size(800.0, 520.0)
        .root(root)
        .run()
        .expect("event loop failed");
}
