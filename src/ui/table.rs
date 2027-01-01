//! Presents a list of book ids as a table.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        menu::{PopupMenu, PopupMenuItem},
        table::{Column, ColumnSort, TableDelegate, TableState},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    browser::{Browser, BrowserEvent},
    scaled,
};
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
    /// Shown in the empty filter.
    hint: &'static str,
}

pub const TITLE: usize = 0;
pub const AUTHORS: usize = 1;
pub const SERIES: usize = 2;
pub const GENRES: usize = 3;
pub const LANG: usize = 4;
pub const DATE: usize = 5;
pub const SIZE: usize = 6;
const ACTION: usize = 7;

const COLUMNS: [ColumnSpec; 8] = [
    ColumnSpec { name: "Название", width: 224.0, sort: Some(SortKey::Title), hint: "Фильтр" },
    ColumnSpec { name: "Авторы", width: 170.0, sort: Some(SortKey::Authors), hint: "Фильтр" },
    ColumnSpec { name: "Серия", width: 125.0, sort: Some(SortKey::Series), hint: "Фильтр" },
    ColumnSpec { name: "Жанры", width: 125.0, sort: None, hint: "Фильтр" },
    ColumnSpec { name: "Язык", width: 74.0, sort: Some(SortKey::Lang), hint: "Код" },
    ColumnSpec { name: "Добавлена", width: 122.0, sort: Some(SortKey::Date), hint: "Годы" },
    ColumnSpec { name: "Размер", width: 88.0, sort: Some(SortKey::Size), hint: "" },
    ColumnSpec { name: "", width: 96.0, sort: None, hint: "" },
];

pub const HEADER_HEIGHT: f32 = 62.0;
pub const ROW_HEIGHT: f32 = 32.0;

/// One input per column up to the size, in the order of the columns.
pub fn filter_inputs(window: &mut Window, cx: &mut App) -> Vec<Entity<InputState>> {
    COLUMNS[..SIZE]
        .iter()
        .map(|spec| cx.new(|cx| InputState::new(window, cx).placeholder(spec.hint)))
        .collect()
}

pub struct Books {
    catalog: Arc<Catalog>,
    filters: Vec<Entity<InputState>>,
    pub rows: Vec<u32>,
    browser: WeakEntity<Browser>,
    /// Books being fetched.
    pub fetching: HashSet<u32>,
    /// File names present in the download folder.
    pub saved: HashSet<String>,
}

impl Books {
    pub fn new(
        catalog: Arc<Catalog>,
        filters: Vec<Entity<InputState>>,
        saved: HashSet<String>,
        browser: WeakEntity<Browser>,
    ) -> Self {
        Self { catalog, filters, rows: Vec::new(), browser, fetching: HashSet::new(), saved }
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

pub fn size_label(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        1..1_000_000 => format!("{} КБ", bytes.div_ceil(1000)),
        1_000_000..1_000_000_000 => format!("{:.1} МБ", bytes as f64 / 1e6),
        _ => format!("{:.1} ГБ", bytes as f64 / 1e9),
    }
}

impl TableDelegate for Books {
    fn columns_count(&self, _: &App) -> usize {
        COLUMNS.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, index: usize, cx: &App) -> Column {
        let spec = &COLUMNS[index];
        let column = Column::new(index.to_string(), spec.name).width(scaled(spec.width, cx)).movable(false);
        let column = if spec.sort.is_some() { column.sortable() } else { column };
        match index {
            TITLE => column.min_width(scaled(200., cx)),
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

    fn render_th(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let spec = &COLUMNS[index];
        if index == SIZE {
            // At the height of the names above the filters.
            return div().flex_1().h(scaled(HEADER_HEIGHT, cx)).pt_2().child(spec.name).into_any_element();
        }
        let Some(filter) = self.filters.get(index) else {
            let used = self.filters.iter().any(|filter| !filter.read(cx).value().is_empty());
            let browser = self.browser.clone();
            let reset = Button::new("reset-columns").ghost().xsmall().label("Сбросить").on_click(
                move |_, window, cx| {
                    cx.stop_propagation();
                    browser.update(cx, |browser, cx| browser.clear_columns(window, cx)).ok();
                },
            );
            // In line with the filters.
            return v_flex()
                .h(scaled(HEADER_HEIGHT, cx))
                .pb_2()
                .justify_end()
                .when(used, |el| el.child(reset))
                .into_any_element();
        };
        let active = !filter.read(cx).value().trim().is_empty();
        let tooltip = match index {
            LANG => "Код языка или несколько: ru, uk",
            DATE => "Год, месяц или период: 2020, 2020-05, 2015-2020, >2015",
            GENRES => "Начало слов из названия жанра",
            _ => "Начало слов",
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(div().truncate().when(active, |el| el.text_color(cx.theme().foreground)).child(spec.name))
            .child(
                // A click into the input is not a click on the header.
                div()
                    .id(("filter", index))
                    .w_full()
                    .text_left()
                    .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Input::new(filter)
                            .xsmall()
                            // The narrow ones need the room for the text.
                            .cleanable(index < LANG)
                            .aria_label(format!("Фильтр: {}", spec.name)),
                    ),
            )
            .into_any_element()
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
        let note = match column {
            TITLE if !book.ext().eq_ignore_ascii_case("fb2") => Some((book.title(), book.format())),
            SERIES if !book.series().is_empty() => {
                book.series_number().map(|number| (book.series(), format!("#{number}")))
            }
            _ => None,
        };
        if let Some((text, note)) = note {
            // The note stays in view when the text does not fit.
            return h_flex()
                .w_full()
                .gap_1()
                .child(div().min_w_0().truncate().child(text.to_owned()))
                .child(div().flex_shrink_0().text_color(cx.theme().muted_foreground).child(note))
                .into_any_element();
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
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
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
        let find = |column: usize, text: String| {
            let browser = self.browser.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                browser.update(cx, |browser, cx| browser.find(column, text.clone(), window, cx)).ok();
            }
        };
        let mut menu = menu.item(
            PopupMenuItem::new(if saved { "Открыть" } else { "Скачать и открыть" })
                .disabled(self.fetching.contains(&id))
                .on_click(emit(BrowserEvent::Open)),
        );
        for other in self.catalog.other_formats(id) {
            let book = self.catalog.book(other);
            let action =
                if self.is_saved(&book) { "Открыть" } else { "Скачать и открыть" };
            let browser = self.browser.clone();
            menu = menu.item(
                PopupMenuItem::new(format!("{action} {}, {}", book.format(), size_label(book.size())))
                    .disabled(self.fetching.contains(&other))
                    .on_click(move |_, _, cx| {
                        browser.update(cx, |_, cx| cx.emit(BrowserEvent::Open(other))).ok();
                    }),
            );
        }
        if saved {
            menu = menu.item(PopupMenuItem::new("Показать в папке").on_click(emit(BrowserEvent::Reveal)));
        }
        if !book.authors().is_empty() || !book.series().is_empty() {
            menu = menu.separator();
        }
        // Anthologies can list dozens of authors; the first few are enough for a menu.
        for author in book.authors().split(", ").filter(|author| !author.is_empty()).take(5) {
            menu = menu.item(
                PopupMenuItem::new(format!("Найти: {author}")).on_click(find(AUTHORS, author.to_owned())),
            );
        }
        let authors: Vec<String> =
            book.authors().split(", ").filter(|name| !name.is_empty()).take(5).map(str::to_owned).collect();
        let save_author = |author: String, browser: WeakEntity<Browser>| {
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                browser.update(cx, |browser, cx| browser.save_author(&author, cx)).ok();
            }
        };
        const SAVE_AUTHOR: &str = "Скачать все книги автора";
        if let [author] = &authors[..] {
            let save = save_author(author.clone(), self.browser.clone());
            menu = menu.item(PopupMenuItem::new(SAVE_AUTHOR).on_click(save));
        } else if !authors.is_empty() {
            let browser = self.browser.clone();
            let submenu = PopupMenu::build(window, cx, move |mut menu, _, _| {
                for author in &authors {
                    let save = save_author(author.clone(), browser.clone());
                    menu = menu.item(PopupMenuItem::new(author.clone()).on_click(save));
                }
                menu
            });
            menu = menu.item(PopupMenuItem::submenu(SAVE_AUTHOR, submenu));
        }
        if !book.series().is_empty() {
            menu = menu
                .item(PopupMenuItem::new("Найти всю серию").on_click(find(SERIES, book.series().to_owned())));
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
