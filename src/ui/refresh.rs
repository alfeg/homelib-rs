//! Asks which torrent to take the catalogue from. A torrent never changes, so new books come with a new
//! link.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        input::{Input, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::scaled;
use crate::core::config::parse_info_hash;

/// Calls `accept` with the link to use, which is `current` when no other one is given. `separate` tells that
/// the books are in another torrent.
pub fn ask(
    current: String,
    separate: bool,
    accept: impl Fn(String, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let shown = cx.new(|cx| InputState::new(window, cx).default_value(current.clone()));
    let new = cx.new(|cx| InputState::new(window, cx).placeholder("magnet:?xt=urn:btih:…"));

    let submit = Rc::new({
        let new = new.clone();
        move |window: &mut Window, cx: &mut App| {
            let link = new.read(cx).value().trim().to_owned();
            let link = if link.is_empty() { current.clone() } else { link };
            let valid = parse_info_hash(&link).is_ok();
            if valid {
                accept(link, window, cx);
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
