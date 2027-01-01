//! Version, links, and the licenses of everything inside the program.

use std::ops::Range;

use gpui_kit::{
    component::{
        ActiveTheme as _, button::Button, h_flex, link::Link, scroll::ScrollableElement as _, v_flex,
    },
    *,
};

use crate::core::{server, update};

const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Made by `tools/licenses.py`.
const LICENSES: &str = include_str!("../../assets/licenses.txt");

pub struct Close;

pub struct About {
    lines: Vec<&'static str>,
    /// A newer version of HomeLib, if one is known.
    update: Option<SharedString>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<Close> for About {}

impl About {
    pub fn new(update: Option<SharedString>) -> Self {
        Self { lines: LICENSES.lines().collect(), update, scroll: UniformListScrollHandle::new() }
    }
}

impl Render for About {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let list = uniform_list(
            "licenses",
            self.lines.len(),
            cx.processor(|this, range: Range<usize>, _, _| {
                // An empty line still needs its height.
                let line = |i: usize| if this.lines[i].is_empty() { " " } else { this.lines[i] };
                range.map(|i| div().h(rems(1.125)).whitespace_nowrap().child(line(i))).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();

        v_flex()
            .size_full()
            .p_6()
            .gap_4()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("О программе"))
                    .child(
                        Button::new("close-about")
                            .label("Назад")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Close))),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(format!("HomeLib {}", update::CURRENT))
                    .children(self.update.clone().map(|version| {
                        h_flex().child(
                            Link::new("update")
                                .href(update::PAGE)
                                .child(format!("Доступна версия {version}")),
                        )
                    }))
                    .child(h_flex().child(Link::new("repository").href(REPOSITORY).child(REPOSITORY))),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .text_sm()
                    .text_color(muted)
                    .child(Link::new("torrserve").href(server::HOMEPAGE).child("TorrServe"))
                    .child(div().max_w_full().child(format!(
                        "{} не входит в HomeLib. Это отдельная программа под лицензией GPL-3.0.",
                        server::VERSION
                    ))),
            )
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Лицензии использованных библиотек"))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
