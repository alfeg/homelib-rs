//! Search, filters and the table of books.

use std::{collections::HashSet, sync::Arc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IndexPath, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        searchable_list::SearchableListItem,
        select::{Select, SelectEvent, SelectState},
        table::{DataTable, TableEvent, TableState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    grouped, scaled,
    table::{self, Books},
};
use crate::core::{
    catalog::Catalog,
    filter::Columns,
    genres,
    search::{Query, Results, SortKey, search},
};

pub enum BrowserEvent {
    /// Fetch the book into the download folder.
    Save(u32),
    /// Open the book, fetching it first if needed.
    Open(u32),
    Reveal(u32),
    /// Show the list of libraries.
    Libraries,
    /// Fetch all of them. `similar` of them match only by similar words.
    SaveAll {
        title: String,
        ids: Vec<u32>,
        similar: usize,
    },
}

/// A line of a drop-down filter. Without a code it is no filter.
#[derive(Clone)]
struct Choice {
    code: Option<String>,
    title: SharedString,
}

impl SearchableListItem for Choice {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.code
    }
}

const ANY_FORMAT: &str = "Все форматы";

pub struct Browser {
    catalog: Arc<Catalog>,
    query: Query,
    results: Results,
    /// Genre codes, labels and counts as listed.
    genres: Arc<Vec<(String, SharedString, usize)>>,
    text: Entity<InputState>,
    year_from: Entity<InputState>,
    year_to: Entity<InputState>,
    lang: Entity<SelectState<Vec<Choice>>>,
    format: Entity<SelectState<Vec<Choice>>>,
    /// Whether there is anything to choose from.
    has_formats: bool,
    /// Empty when there is only one.
    library: Entity<SelectState<Vec<Choice>>>,
    /// Inputs in the table header, one per column.
    filters: Vec<Entity<InputState>>,
    pub table: Entity<TableState<Books>>,
    genre_scroll: UniformListScrollHandle,
    search_task: Option<Task<()>>,
    langs_ready: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BrowserEvent> for Browser {}

impl Browser {
    pub fn new(
        catalog: Arc<Catalog>,
        saved: HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input =
            |placeholder: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let text = input("Название, автор или серия");
        let year_from = input("с");
        let year_to = input("по");
        let any = Choice { code: None, title: "Все языки".into() };
        let lang = cx.new(|cx| SelectState::new(vec![any], Some(IndexPath::default()), window, cx));
        let any = Choice { code: None, title: ANY_FORMAT.into() };
        let format = cx.new(|cx| SelectState::new(vec![any], Some(IndexPath::default()), window, cx));
        let mut libraries = vec![Choice { code: None, title: "Все библиотеки".into() }];
        libraries.extend(
            catalog.sources.iter().enumerate().map(|(id, source)| Choice {
                code: Some(id.to_string()),
                title: source.title.clone().into(),
            }),
        );
        let library = cx.new(|cx| SelectState::new(libraries, Some(IndexPath::default()), window, cx));
        let filters = table::filter_inputs(window, cx);
        let books = Books::new(catalog.clone(), filters.clone(), saved, cx.weak_entity());
        let table = cx.new(|cx| TableState::new(books, window, cx).col_selectable(false).col_movable(false));

        let mut subscriptions: Vec<_> = [&text, &year_from, &year_to]
            .into_iter()
            .chain(&filters)
            .map(|input| {
                cx.subscribe(input, |this, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.read_inputs(cx);
                        this.search(Duration::from_millis(150), None, cx);
                    }
                })
            })
            .collect();
        subscriptions.push(cx.subscribe(&lang, |this, _, event: &SelectEvent<Vec<Choice>>, cx| {
            let SelectEvent::Confirm(value) = event;
            this.query.lang = value.clone().flatten();
            this.search(Duration::ZERO, None, cx);
        }));
        subscriptions.push(cx.subscribe(&format, |this, _, event: &SelectEvent<Vec<Choice>>, cx| {
            let SelectEvent::Confirm(value) = event;
            this.query.format = value.clone().flatten();
            this.search(Duration::ZERO, None, cx);
        }));
        subscriptions.push(cx.subscribe(&library, |this, _, event: &SelectEvent<Vec<Choice>>, cx| {
            let SelectEvent::Confirm(value) = event;
            this.query.source = value.clone().flatten().and_then(|id| id.parse().ok());
            this.search(Duration::ZERO, None, cx);
        }));
        subscriptions.push(cx.subscribe(&table, |this, _, event, cx| {
            if let TableEvent::DoubleClickedRow(row) = event
                && let Some(id) = this.results.books.get(*row)
            {
                cx.emit(BrowserEvent::Open(*id));
            }
        }));
        text.update(cx, |text, cx| text.focus(window, cx));

        let mut this = Self {
            catalog,
            query: Query::default(),
            results: Results::default(),
            genres: Default::default(),
            text,
            year_from,
            year_to,
            lang,
            format,
            has_formats: false,
            library,
            filters,
            table,
            genre_scroll: UniformListScrollHandle::new(),
            search_task: None,
            langs_ready: false,
            _subscriptions: subscriptions,
        };
        this.search(Duration::ZERO, Some(window.window_handle()), cx);
        this
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    pub fn summary(&self) -> String {
        let total = grouped(self.catalog.len());
        match self.results.books.len() {
            found if found == self.catalog.len() => format!("Книг: {total}"),
            found => {
                let text = format!("Найдено {} из {total}", grouped(found));
                match self.results.similar {
                    0 => text,
                    similar if similar == found => format!("{text}, все по похожим словам"),
                    similar => format!("{text}, по похожим словам {}", grouped(similar)),
                }
            }
        }
    }

    /// Without a filter it would be the whole library, hundreds of gigabytes.
    fn is_filtered(&self) -> bool {
        self.results.books.len() < self.catalog.len()
    }

    fn save_found(&mut self, cx: &mut Context<Self>) {
        cx.emit(BrowserEvent::SaveAll {
            title: "Скачать всё найденное".into(),
            ids: self.results.books.clone(),
            similar: self.results.similar,
        });
    }

    pub fn save_author(&mut self, author: &str, cx: &mut Context<Self>) {
        let ids = self.catalog.books_by(author);
        cx.emit(BrowserEvent::SaveAll {
            title: format!("Скачать все книги: {author}"), ids, similar: 0
        });
    }

    pub fn sort_by(&mut self, key: SortKey, descending: bool, cx: &mut Context<Self>) {
        self.query.sort = key;
        self.query.descending = descending;
        self.search(Duration::ZERO, None, cx);
    }

    /// Filters one column of the table and clears everything else, so that nothing hides the
    /// matches.
    pub fn find(&mut self, column: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.query.genres.clear();
        self.reset_years(window, cx);
        self.reset_lang(window, cx);
        self.reset_format(window, cx);
        self.query.source = None;
        self.library
            .update(cx, |library, cx| library.set_selected_index(Some(IndexPath::default()), window, cx));
        self.reset_columns(window, cx);
        self.text.update(cx, |input, cx| input.set_value("", window, cx));
        self.filters[column].update(cx, |input, cx| input.set_value(text, window, cx));
        self.read_inputs(cx);
        self.search(Duration::ZERO, None, cx);
    }

    fn read_inputs(&mut self, cx: &App) {
        // A half-typed year is not a filter yet.
        let year = |input: &Entity<InputState>| {
            input.read(cx).value().trim().parse::<u32>().ok().filter(|year| *year >= 1000)
        };
        self.query.text = self.text.read(cx).value().to_string();
        self.query.year_from = year(&self.year_from);
        self.query.year_to = year(&self.year_to);
        let column = |index: usize| self.filters[index].read(cx).value().to_string();
        self.query.columns = Columns {
            title: column(table::TITLE),
            authors: column(table::AUTHORS),
            series: column(table::SERIES),
            genres: column(table::GENRES),
            lang: column(table::LANG),
            date: column(table::DATE),
        };
    }

    pub fn clear_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_columns(window, cx);
        self.read_inputs(cx);
        self.search(Duration::ZERO, None, cx);
    }

    fn reset_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in &self.filters {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn reset_years(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in [&self.year_from, &self.year_to] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn reset_lang(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.lang = None;
        self.lang.update(cx, |lang, cx| lang.set_selected_index(Some(IndexPath::default()), window, cx));
    }

    fn reset_format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.format = None;
        self.format
            .update(cx, |format, cx| format.set_selected_index(Some(IndexPath::default()), window, cx));
    }

    fn toggle_genre(&mut self, code: &str, cx: &mut Context<Self>) {
        match self.query.genres.iter().position(|g| g == code) {
            Some(at) => {
                self.query.genres.remove(at);
            }
            None => self.query.genres.push(code.to_owned()),
        }
        self.search(Duration::ZERO, None, cx);
        cx.notify();
    }

    /// Runs the current query off the UI thread. A newer call replaces a pending one, so stale
    /// results never arrive.
    fn search(&mut self, delay: Duration, window: Option<AnyWindowHandle>, cx: &mut Context<Self>) {
        let catalog = self.catalog.clone();
        let query = self.query.clone();
        self.search_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let results = cx.background_spawn(async move { search(&catalog, &query) }).await;
            this.update(cx, |this, cx| this.show(results, cx)).ok();
            if let Some(window) = window {
                window
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| this.fill_choices(window, cx)).ok()
                    })
                    .ok();
            }
        }));
    }

    fn show(&mut self, results: Results, cx: &mut Context<Self>) {
        let mut listed: Vec<_> = results
            .genres
            .iter()
            .map(|(code, count)| (code.clone(), SharedString::from(genres::label(code).to_owned()), *count))
            .collect();
        // A chosen genre stays visible even without matches, or it could not be unchecked.
        for code in &self.query.genres {
            if !listed.iter().any(|(listed, ..)| listed == code) {
                listed.push((code.clone(), genres::label(code).to_owned().into(), 0));
            }
        }
        self.genres = Arc::new(listed);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().rows = results.books.clone();
            table.clear_selection(cx);
            if !results.books.is_empty() {
                table.scroll_to_row(0, cx);
            }
            cx.notify();
        });
        self.results = results;
        cx.notify();
    }

    /// The first search has no filters, so it lists every language and format of the collection.
    fn fill_choices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.langs_ready, true) {
            return;
        }
        let mut items = vec![Choice { code: None, title: "Все языки".into() }];
        items.extend(self.results.langs.iter().map(|(code, count)| {
            let name = if code.is_empty() { "не указан" } else { code };
            Choice { code: Some(code.clone()), title: format!("{name} ({})", grouped(*count)).into() }
        }));
        self.lang.update(cx, |lang, cx| {
            lang.set_items(items, window, cx);
            lang.set_selected_index(Some(IndexPath::default()), window, cx);
        });

        let mut items = vec![Choice { code: None, title: "Все библиотеки".into() }];
        let sources = self.catalog.sources.iter().zip(&self.results.sources).enumerate();
        items.extend(sources.map(|(id, (source, count))| Choice {
            code: Some(id.to_string()),
            title: format!("{} ({})", source.title, grouped(*count)).into(),
        }));
        self.library.update(cx, |library, cx| {
            library.set_items(items, window, cx);
            library.set_selected_index(Some(IndexPath::default()), window, cx);
        });

        self.has_formats = self.results.formats.len() > 1;
        let mut items = vec![Choice { code: None, title: ANY_FORMAT.into() }];
        items.extend(self.results.formats.iter().map(|(code, count)| {
            let name = if code.is_empty() { "не указан" } else { code };
            Choice { code: Some(code.clone()), title: format!("{name} ({})", grouped(*count)).into() }
        }));
        self.format.update(cx, |format, cx| {
            format.set_items(items, window, cx);
            format.set_selected_index(Some(IndexPath::default()), window, cx);
        });
        cx.notify();
    }

    fn section(&self, title: &'static str, reset: Option<Button>, cx: &App) -> Div {
        h_flex()
            .h_6()
            .justify_between()
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(title))
            .children(reset)
    }

    fn render_genres(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let genres = self.genres.clone();
        let selected = self.query.genres.clone();
        let browser = cx.weak_entity();
        let muted = cx.theme().muted_foreground;
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                uniform_list("genres", genres.len(), move |range, _, _| {
                    range
                        .map(|i| {
                            let (code, label, count) = &genres[i];
                            let browser = browser.clone();
                            let clicked = code.clone();
                            h_flex()
                                .w_full()
                                .h_7()
                                .pr_3()
                                .gap_2()
                                .child(
                                    div().flex_1().min_w_0().truncate().child(
                                        Checkbox::new(SharedString::from(format!("genre-{code}")))
                                            .label(label.clone())
                                            .tooltip(label.clone())
                                            .checked(selected.contains(code))
                                            .on_change(move |_, _, cx| {
                                                browser
                                                    .update(cx, |this, cx| this.toggle_genre(&clicked, cx))
                                                    .ok();
                                            }),
                                    ),
                                )
                                .child(
                                    div().flex_shrink_0().text_sm().text_color(muted).child(grouped(*count)),
                                )
                        })
                        .collect()
                })
                .track_scroll(&self.genre_scroll)
                .size_full(),
            )
            .vertical_scrollbar(&self.genre_scroll)
    }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reset = |id: &'static str| Button::new(id).ghost().xsmall().label("Сбросить");
        let reset_genres = (!self.query.genres.is_empty()).then(|| {
            reset("reset-genres").on_click(cx.listener(|this, _, _, cx| {
                this.query.genres.clear();
                this.search(Duration::ZERO, None, cx);
                cx.notify();
            }))
        });
        let reset_years = (self.query.year_from.is_some() || self.query.year_to.is_some()).then(|| {
            reset("reset-years").on_click(cx.listener(|this, _, window, cx| {
                this.reset_years(window, cx);
                this.read_inputs(cx);
                this.search(Duration::ZERO, None, cx);
                cx.notify();
            }))
        });
        let years = match self.results.years {
            Some((from, to)) => format!("В найденном: {from}–{to}"),
            None => String::new(),
        };

        let sidebar = v_flex()
            .w(rems(17.5))
            // Large text in a small window must leave room for the table.
            .max_w(relative(0.35))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_4()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        self.section(
                            "Библиотека",
                            Some(
                                Button::new("libraries")
                                    .ghost()
                                    .xsmall()
                                    .label("Изменить")
                                    .tooltip("Добавить библиотеку или выбрать, какие показывать")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::Libraries))),
                            ),
                            cx,
                        ),
                    )
                    .map(|el| match &self.catalog.sources[..] {
                        [source] => el.child(div().truncate().child(source.title.clone())),
                        _ => el.child(Select::new(&self.library).small().accessibility_label("Библиотека")),
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(self.section("Язык", None, cx))
                    .child(Select::new(&self.lang).small().accessibility_label("Язык")),
            )
            .when(self.has_formats, |el| {
                el.child(
                    v_flex()
                        .gap_1()
                        .child(self.section("Формат", None, cx))
                        .child(Select::new(&self.format).small().accessibility_label("Формат")),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(self.section("Год добавления", reset_years, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.year_from).small().aria_label("Год от"))
                            .child("–")
                            .child(Input::new(&self.year_to).small().aria_label("Год до")),
                    )
                    .when(!years.is_empty(), |el| {
                        el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(years))
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .child(self.section("Жанры", reset_genres, cx))
                    .child(self.render_genres(cx)),
            );

        h_flex().size_full().items_start().child(sidebar).child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_flex()
                        .p_3()
                        .gap_2()
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.text).cleanable(true).aria_label("Поиск по библиотеке"),
                            ),
                        )
                        .child(
                            Button::new("save-found")
                                .outline()
                                .label("Скачать найденное")
                                .tooltip(if self.is_filtered() {
                                    "Скачать все книги из таблицы"
                                } else {
                                    "Сначала отберите книги поиском или фильтрами"
                                })
                                .disabled(!self.is_filtered() || self.results.books.is_empty())
                                .on_click(cx.listener(|this, _, _, cx| this.save_found(cx))),
                        ),
                )
                .child(
                    // A table with a height of its own takes the text size from here.
                    div().flex_1().min_h_0().text_sm().child(
                        DataTable::new(&self.table)
                            .with_size(Size::Size(scaled(table::ROW_HEIGHT, cx)))
                            .bordered(false)
                            .stripe(true)
                            .header_row_height(scaled(table::HEADER_HEIGHT, cx))
                            .accessibility_label("Книги"),
                    ),
                ),
        )
    }
}
