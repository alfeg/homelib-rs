//! Presents a list of book ids as a table.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{PopupMenu, PopupMenuItem},
        table::{Column, ColumnSort, TableDelegate, TableState},
        v_flex,
    },
    *,
};

use super::browser::{Browser, BrowserEvent};
use crate::core::{
    books,
    catalog::{Book, Catalog},
    genres,
    search::SortKey,
};

struct ColumnSpec {
    name: &'static str,
    width: f32,
    sort: Option<SortKey>,
}

const TITLE: usize = 0;
const AUTHORS: usize = 1;
const SERIES: usize = 2;
const GENRES: usize = 3;
const LANG: usize = 4;
const DATE: usize = 5;
const SIZE: usize = 6;
const ACTION: usize = 7;

const COLUMNS: [ColumnSpec; 8] = [
    ColumnSpec { name: "Название", width: 224.0, sort: Some(SortKey::Title) },
    ColumnSpec { name: "Авторы", width: 170.0, sort: Some(SortKey::Authors) },
    ColumnSpec { name: "Серия", width: 130.0, sort: Some(SortKey::Series) },
    ColumnSpec { name: "Жанры", width: 145.0, sort: None },
    ColumnSpec { name: "Язык", width: 64.0, sort: Some(SortKey::Lang) },
    ColumnSpec { name: "Добавлена", width: 102.0, sort: Some(SortKey::Date) },
    ColumnSpec { name: "Размер", width: 80.0, sort: Some(SortKey::Size) },
    ColumnSpec { name: "", width: 96.0, sort: None },
];

pub struct Books {
    catalog: Arc<Catalog>,
    pub rows: Vec<u32>,
    browser: WeakEntity<Browser>,
    /// Books being fetched.
    pub fetching: HashSet<u32>,
    /// File names present in the download folder.
    pub saved: HashSet<String>,
}

impl Books {
    pub fn new(catalog: Arc<Catalog>, saved: HashSet<String>, browser: WeakEntity<Browser>) -> Self {
        Self { catalog, rows: Vec::new(), browser, fetching: HashSet::new(), saved }
    }

    fn is_saved(&self, book: &Book) -> bool {
        !self.saved.is_empty() && self.saved.contains(&books::file_name(book))
    }

    fn cell(book: &Book, column: usize) -> String {
        match column {
            TITLE => book.title().to_owned(),
            AUTHORS => book.authors().to_owned(),
            SERIES => book.series_label(),
            GENRES => book.genres().map(genres::label).collect::<Vec<_>>().join(", "),
            LANG => book.lang().to_owned(),
            DATE => book.date_label(),
            SIZE => size_label(book.size()),
            _ => String::new(),
        }
    }
}

fn size_label(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        1..1_000_000 => format!("{} КБ", bytes.div_ceil(1000)),
        _ => format!("{:.1} МБ", bytes as f64 / 1e6),
    }
}

impl TableDelegate for Books {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, index: usize, _: &App) -> Column {
        let spec = &COLUMNS[index];
        let column = Column::new(index.to_string(), spec.name).width(px(spec.width)).movable(false);
        let column = if spec.sort.is_some() { column.sortable() } else { column };
        match index {
            TITLE => column.min_width(px(200.)),
            SIZE => column.text_right(),
            ACTION => column.resizable(false).fixed_right(),
            _ => column,
        }
    }

    fn fill_column(&self, index: usize, _: &App) -> bool {
        index == TITLE
    }

    fn perform_sort(
        &mut self,
        index: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let key = match sort {
            ColumnSort::Default => SortKey::Relevance,
            _ => COLUMNS[index].sort.unwrap_or_default(),
        };
        let descending = matches!(sort, ColumnSort::Descending);
        self.browser.update(cx, |browser, cx| browser.sort_by(key, descending, cx)).ok();
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let id = self.rows[row];
        let book = self.catalog.book(id);
        if column == ACTION {
            let fetching = self.fetching.contains(&id);
            let saved = self.is_saved(&book);
            let browser = self.browser.clone();
            let label = if saved { "Открыть" } else { "Скачать" };
            let button = Button::new(("get", id as usize)).xsmall().label(label);
            let button = if saved { button.ghost() } else { button.outline() };
            let button = button
                .loading(fetching)
                .disabled(fetching)
                .accessibility_label(format!("{label}: {}", book.title()))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let event = if saved { BrowserEvent::Open(id) } else { BrowserEvent::Save(id) };
                    browser.update(cx, |_, cx| cx.emit(event)).ok();
                });
            return h_flex().size_full().items_center().child(button).into_any_element();
        }
        let text = Self::cell(&book, column);
        let cell = div().w_full().truncate();
        match column {
            LANG..=SIZE => cell.text_color(cx.theme().muted_foreground),
            _ => cell,
        }
        .child(text)
        .into_any_element()
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        (column != ACTION).then(|| Self::cell(&self.catalog.book(self.rows[row]), column).into())
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        Self::cell(&self.catalog.book(self.rows[row]), column)
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(id) = self.rows.get(row).copied() else { return menu };
        let book = self.catalog.book(id);
        let saved = self.is_saved(&book);
        let emit = |event: fn(u32) -> BrowserEvent| {
            let browser = self.browser.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                browser.update(cx, |_, cx| cx.emit(event(id))).ok();
            }
        };
        let find = |text: String| {
            let browser = self.browser.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                browser.update(cx, |browser, cx| browser.find(text.clone(), window, cx)).ok();
            }
        };
        let mut menu = menu.item(
            PopupMenuItem::new(if saved { "Открыть" } else { "Скачать и открыть" })
                .disabled(self.fetching.contains(&id))
                .on_click(emit(BrowserEvent::Open)),
        );
        if saved {
            menu = menu.item(PopupMenuItem::new("Показать в папке").on_click(emit(BrowserEvent::Reveal)));
        }
        if !book.authors().is_empty() || !book.series().is_empty() {
            menu = menu.separator();
        }
        // Anthologies can list dozens of authors; the first few are enough for a menu.
        for author in book.authors().split(", ").filter(|author| !author.is_empty()).take(5) {
            menu =
                menu.item(PopupMenuItem::new(format!("Найти: {author}")).on_click(find(author.to_owned())));
        }
        if !book.series().is_empty() {
            menu = menu.item(PopupMenuItem::new("Найти всю серию").on_click(find(book.series().to_owned())));
        }
        menu
    }

    fn render_empty(&mut self, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        v_flex().size_full().items_center().justify_center().gap_1().child("Книги не найдены").child(
            h_flex()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Попробуйте другой запрос или сбросьте фильтры"),
        )
    }
}
