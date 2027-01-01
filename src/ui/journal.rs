//! The panel with what happened, above the status bar.

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    *,
};

use crate::core::journal;

pub fn panel(close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    let entries = journal::entries();
    let empty = entries.is_empty();
    let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
    let rows = entries.into_iter().map(|entry| {
        let mut lines = entry.text.lines().map(str::to_owned);
        let first = lines.next().unwrap_or_default();
        let color = if entry.failed { danger } else { cx.theme().foreground };
        h_flex()
            .items_start()
            .gap_3()
            .text_sm()
            .child(div().flex_shrink_0().text_color(muted).child(entry.time))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(color).child(first))
                    .children(lines.map(|line| div().text_color(muted).child(line))),
            )
    });
    v_flex()
        .h(rems(15.))
        // Large text in a small window must leave room for the books.
        .max_h(relative(0.5))
        .flex_shrink_0()
        .bg(cx.theme().background)
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child("Журнал"))
                .child(
                    Button::new("copy-journal")
                        .ghost()
                        .xsmall()
                        .label("Скопировать")
                        .disabled(empty)
                        .on_click(|_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(journal::text()))
                        }),
                )
                .child(
                    Button::new("clear-journal").ghost().xsmall().label("Очистить").disabled(empty).on_click(
                        |_, window, _| {
                            journal::clear();
                            window.refresh();
                        },
                    ),
                )
                .child(
                    Button::new("close-journal")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Свернуть")
                        .accessibility_label("Свернуть журнал")
                        .on_click(close),
                ),
        )
        .child(div().id("journal").flex_1().min_h_0().overflow_y_scrollbar().child(
            v_flex().px_3().pb_3().gap_2().children(rows).children(
                empty.then(|| div().text_sm().text_color(muted).child("Пока ничего не происходило")),
            ),
        ))
}
