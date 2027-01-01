//! The list of libraries: which of them to show, their links and their order.

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        form::{Field, Form},
        h_flex,
        input::{Input, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::pick_path;
use crate::core::{config::Library, library};

pub enum LibrariesEvent {
    Save(Vec<Library>),
    Cancel,
}

/// The form of one library.
struct Editor {
    /// `None` for a new one.
    index: Option<usize>,
    name: Entity<InputState>,
    magnet: Entity<InputState>,
    inpx: Entity<InputState>,
    restore: bool,
}

pub struct Libraries {
    /// Nothing changes outside before the list is saved.
    list: Vec<Library>,
    editor: Option<Editor>,
    error: Option<SharedString>,
}

impl EventEmitter<LibrariesEvent> for Libraries {}

impl Libraries {
    pub fn new(list: Vec<Library>) -> Self {
        Self { list, editor: None, error: None }
    }

    fn edit(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let library = index.map(|index| self.list[index].clone()).unwrap_or_default();
        let hint = Library { name: String::new(), ..library.clone() };
        let hint = if index.is_some() { hint.title() } else { "Возьмём из ссылки".into() };
        let mut input = |value: String, placeholder: String| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let editor = Editor {
            index,
            restore: library.restore,
            name: input(library.name, hint),
            magnet: input(library.magnet, "magnet:?xt=urn:btih:…".into()),
            inpx: input(library.inpx_path, "Обычно не нужен".into()),
        };
        editor.magnet.focus_handle(cx).focus(window, cx);
        self.editor = Some(editor);
        self.error = None;
        cx.notify();
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let library = Library {
            name: text(&editor.name),
            magnet: text(&editor.magnet),
            inpx_path: text(&editor.inpx),
            enabled: editor.index.is_none_or(|index| self.list[index].enabled),
            restore: editor.restore,
        };
        let same =
            |other: &Library| (&other.magnet, &other.inpx_path) == (&library.magnet, &library.inpx_path);
        let twin = self.list.iter().enumerate().find(|(i, other)| Some(*i) != editor.index && same(other));
        self.error = library
            .problem()
            .or_else(|| twin.map(|(_, twin)| format!("Такая библиотека уже есть: {}", twin.title())))
            .map(Into::into);
        if self.error.is_none() {
            match editor.index {
                Some(index) => self.list[index] = library,
                None => self.list.push(library),
            }
            self.editor = None;
        }
        cx.notify();
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.editor = None;
        self.error = None;
        cx.notify();
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let library = &self.list[index];
        let title = library.title();
        let note = if !library.enabled {
            "Не показывается"
        } else if library.catalog_magnet().is_some() && !library::is_cached(library) {
            "Список книг будет скачан, обычно до 50 МБ"
        } else if library.magnet.is_empty() {
            "Только каталог, без скачивания книг"
        } else {
            "Список книг уже на диске"
        };
        h_flex()
            .gap_3()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Checkbox::new(("show", index))
                    .checked(library.enabled)
                    .accessibility_label(format!("Показывать книги: {title}"))
                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                        this.list[index].enabled = *checked;
                        this.error = None;
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(title.clone()))
                    .child(div().truncate().text_sm().text_color(cx.theme().muted_foreground).child(note)),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        Button::new(("up", index))
                            .ghost()
                            .small()
                            .icon(IconName::ArrowUp)
                            .tooltip("Выше")
                            .accessibility_label(format!("Выше: {title}"))
                            .disabled(index == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.list.swap(index - 1, index);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("edit", index))
                            .outline()
                            .small()
                            .label("Изменить")
                            .accessibility_label(format!("Изменить: {title}"))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.edit(Some(index), window, cx)),
                            ),
                    )
                    .child(
                        Button::new(("remove", index))
                            .outline()
                            .small()
                            .label("Убрать")
                            .accessibility_label(format!("Убрать: {title}"))
                            .disabled(self.list.len() == 1)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.list.remove(index);
                                this.error = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap_5()
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(
                "Книги отмеченных библиотек показываются вместе. Если книга есть в нескольких, она берётся из той, \
                 что выше.",
            ))
            .child(v_flex().gap_2().children((0..self.list.len()).map(|index| self.render_row(index, cx))))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("add")
                            .outline()
                            .label("Добавить библиотеку")
                            .on_click(cx.listener(|this, _, window, cx| this.edit(None, window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel")
                            .label("Отмена")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(LibrariesEvent::Cancel))),
                    )
                    .child(Button::new("save").primary().label("Сохранить").on_click(cx.listener(
                        |this, _, _, cx| {
                            if this.list.iter().any(|library| library.enabled) {
                                cx.emit(LibrariesEvent::Save(this.list.clone()));
                            } else {
                                this.error = Some("Отметьте хотя бы одну библиотеку".into());
                                cx.notify();
                            }
                        },
                    ))),
            )
    }

    fn render_editor(&self, editor: &Editor, cx: &mut Context<Self>) -> Div {
        let inpx = editor.inpx.clone();
        let form = Form::vertical()
            .child(
                Field::new()
                    .label("Magnet-ссылка библиотеки")
                    .description("Скачивается только каталог, а затем отдельные книги, не вся раздача.")
                    .child(Input::new(&editor.magnet).aria_label("Magnet-ссылка библиотеки")),
            )
            .child(
                Field::new()
                    .label("Название")
                    .child(Input::new(&editor.name).aria_label("Название библиотеки")),
            )
            .child(
                Field::new()
                    .label("Каталог INPX отдельно")
                    .description(
                        "Если каталога нет в самой раздаче: magnet-ссылка другой раздачи или файл на диске.",
                    )
                    .child(
                        h_flex().gap_2().child(div().flex_1().child(Input::new(&editor.inpx))).child(
                            Button::new("pick-inpx")
                                .label("Выбрать…")
                                .on_click(move |_, window, cx| pick_path(inpx.clone(), false, window, cx)),
                        ),
                    ),
            )
            .child(
                Field::new()
                    .label("Переупакованные раздачи")
                    .description(
                        "В раздачах для программы FLibrary картинки лежат отдельно от книг, а вместо EPUB архив 7z. \
                         HomeLib соберёт обычные FB2 и EPUB. На другие раздачи это не влияет.",
                    )
                    .child(
                        Checkbox::new("restore")
                            .label("Собирать книги")
                            .checked(editor.restore)
                            .on_change(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(editor) = &mut this.editor {
                                    editor.restore = *checked;
                                }
                                cx.notify();
                            })),
                    ),
            );
        v_flex().gap_5().child(form).child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("back")
                        .label("Назад")
                        .on_click(cx.listener(|this, _, _, cx| this.close_editor(cx))),
                )
                .child(
                    Button::new("accept")
                        .primary()
                        .label(if editor.index.is_some() { "Готово" } else { "Добавить" })
                        .on_click(cx.listener(|this, _, _, cx| this.accept(cx))),
                ),
        )
    }
}

impl Render for Libraries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, content) = match &self.editor {
            Some(editor) => (
                if editor.index.is_some() {
                    "Библиотека"
                } else {
                    "Новая библиотека"
                },
                self.render_editor(editor, cx),
            ),
            None => ("Библиотеки", self.render_list(cx)),
        };
        div().id("libraries").size_full().overflow_y_scrollbar().child(
            v_flex()
                .w_full()
                .max_w(rems(44.))
                .mx_auto()
                .p_6()
                .gap_5()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(title))
                .when_some(self.error.clone(), |el, error| el.child(Alert::error("libraries-error", error)))
                .child(content),
        )
    }
}
