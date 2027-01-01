//! Asks which torrent to take the catalogue from. A torrent never changes, so new books come with a new
//! link.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputState},
        radio::RadioGroup,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::scaled;
use crate::core::config::{Library, parse_info_hash};

/// Calls `accept` with the library and the link to use, which is the current one when no other is given.
/// `libraries` are those with a catalogue in a torrent, at least one.
pub fn ask(
    libraries: Vec<Library>,
    accept: impl Fn(Library, String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let current_link = |library: &Library| library.catalog_magnet().unwrap_or_default().to_owned();
    let first = current_link(&libraries[0]);
    let shown = cx.new(|cx| InputState::new(window, cx).default_value(first));
    let chosen = Rc::new(Cell::new(0));
    let libraries = Rc::new(libraries);
    let new = cx.new(|cx| InputState::new(window, cx).placeholder("magnet:?xt=urn:btih:…"));

    let submit = Rc::new({
        let (new, chosen, libraries) = (new.clone(), chosen.clone(), libraries.clone());
        move |window: &mut Window, cx: &mut App| {
            let library = &libraries[chosen.get()];
            let new = new.read(cx).value().trim().to_owned();
            let link = if new.is_empty() { current_link(library) } else { new };
            let valid = parse_info_hash(&link).is_ok();
            if valid {
                accept(library.clone(), link, window, cx);
            }
            valid
        }
    });

    // The dialog takes the focus when it opens, and this runs again on every redraw.
    let opening = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if opening.replace(false) {
            new.focus_handle(cx).focus(window, cx);
        }
        let muted = cx.theme().muted_foreground;
        let link = new.read(cx).value().trim().to_owned();
        let error = (!link.is_empty()).then(|| parse_info_hash(&link).err()).flatten();
        let label = |text: &'static str| div().text_sm().font_weight(FontWeight::MEDIUM).child(text);
        let separate = libraries[chosen.get()].has_separate_catalog();
        let choice = (libraries.len() > 1).then(|| {
            let (chosen, libraries, shown) = (chosen.clone(), libraries.clone(), shown.clone());
            RadioGroup::vertical("library")
                .children(libraries.iter().map(Library::title))
                .selected_index(Some(chosen.get()))
                .on_change(move |index, window, cx| {
                    chosen.set(*index);
                    let current = current_link(&libraries[*index]);
                    shown.update(cx, |input, cx| input.set_value(current, window, cx));
                    window.refresh();
                })
        });
        let (confirm, click) = (submit.clone(), submit.clone());
        dialog
            .title("Обновить каталог")
            .w(scaled(560., cx))
            .child(
                v_flex()
                    .gap_4()
                    .child(div().text_sm().text_color(muted).child(
                        "Новые книги выходят в новой раздаче. Скопируйте её magnet-ссылку на торрент-трекере и вставьте \
                         сюда. Текущий каталог останется, пока не скачается новый.",
                    ))
                    .children(choice)
                    .when(separate, |el| {
                        el.child(div().text_sm().text_color(muted).child(
                            "Здесь меняется только раздача с каталогом. Раздача с книгами указана в настройках.",
                        ))
                    })
                    .child(v_flex().gap_1().child(label("Сейчас")).child(
                        Input::new(&shown).readonly(true).aria_label("Текущая magnet-ссылка"),
                    ))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(label("Новая ссылка"))
                            .child(Input::new(&new).cleanable(true).aria_label("Новая magnet-ссылка"))
                            .when_some(error.as_ref(), |el, error| {
                                el.child(
                                    div().text_sm().text_color(cx.theme().danger).child(error.to_string()),
                                )
                            }),
                    ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-refresh")
                            .label("Отмена")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("accept-refresh")
                            .primary()
                            .label(if link.is_empty() {
                                "Скачать этот же заново"
                            } else {
                                "Скачать новый каталог"
                            })
                            .disabled(error.is_some())
                            .on_click(move |_, window, cx| {
                                if click(window, cx) {
                                    window.close_dialog(cx);
                                }
                            }),
                    ),
            )
            .on_ok(move |_, window, cx| confirm(window, cx))
    });
}
