//! Asks before fetching many books and tells how it went.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        notification::Notification,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{grouped, scaled, table::size_label};
use crate::core::books::Outcome;

pub struct Plan {
    pub title: SharedString,
    pub count: usize,
    pub bytes: u64,
    /// Already saved or being fetched.
    pub skipped: usize,
    /// Found only by similar words.
    pub similar: usize,
    pub folder: SharedString,
}

pub fn ask(plan: Plan, accept: impl Fn(&mut Window, &mut App) + 'static, window: &mut Window, cx: &mut App) {
    let accept = Rc::new(accept);
    window.open_dialog(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let (confirm, click) = (accept.clone(), accept.clone());
        let size = match plan.bytes {
            0 => String::new(),
            bytes => format!(", {}", size_label(bytes)),
        };
        dialog
            .title(plan.title.clone())
            .w(scaled(512., cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Книг: {}{size}", grouped(plan.count))),
                    )
                    .when(plan.skipped > 0, |el| {
                        el.child(format!("Пропустит уже скачанные: {}", grouped(plan.skipped)))
                    })
                    .when(plan.similar > 0, |el| {
                        el.child(div().text_color(cx.theme().warning).child(format!(
                            "Найдены только по похожим словам: {}. Проверьте, что они нужны",
                            grouped(plan.similar)
                        )))
                    })
                    .child(div().text_sm().text_color(muted).child(format!("Папка: {}", plan.folder)))
                    .child(div().text_sm().text_color(muted).child(
                        "Книги скачиваются по одной. Остановить можно внизу окна, скачанное останется.",
                    )),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("cancel-save-all")
                            .label("Отмена")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("accept-save-all").primary().label("Скачать").on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            click(window, cx);
                        },
                    )),
            )
            .on_ok(move |_, window, cx| {
                confirm(window, cx);
                true
            })
    });
}

pub fn report(result: &anyhow::Result<Outcome>, cancelled: bool) -> Option<Notification> {
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(_) if cancelled => return None,
        Err(e) => {
            return Some(Notification::error(format!("{e:#}")).title("Книги не скачаны").autohide(false));
        }
    };
    let saved = format!("Скачано книг: {}", grouped(outcome.saved));
    let Some(error) = &outcome.error else {
        return Some(Notification::success(saved));
    };
    let rest = if outcome.stopped { ". Остальные не скачивались" } else { "" };
    let text = format!(
        "Не скачано из-за ошибок: {}{rest}. Последняя: {error}\nНажмите, чтобы увидеть все в журнале",
        grouped(outcome.failed)
    );
    Some(Notification::error(text).title(saved).autohide(false))
}
