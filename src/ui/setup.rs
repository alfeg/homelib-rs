//! First run and settings: which library to open and which TorrServe to use.

use std::path::PathBuf;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        alert::Alert,
        button::{Button, ButtonVariants as _},
        form::{Field, Form},
        h_flex,
        input::{Input, InputState},
        radio::RadioGroup,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::core::{
    config::{Config, ServerMode},
    server,
    torrserve::Client,
};

pub enum SetupEvent {
    Submit(Config),
    Cancel,
}

pub struct Setup {
    /// Settings this form does not show are carried through unchanged.
    base: Config,
    magnet: Entity<InputState>,
    inpx: Entity<InputState>,
    url: Entity<InputState>,
    folder: Entity<InputState>,
    mode: ServerMode,
    can_cancel: bool,
    error: Option<SharedString>,
    download_mb: Option<u64>,
    discovered: Option<(String, String)>,
    checking: bool,
    check_result: Option<Result<SharedString, SharedString>>,
}

impl EventEmitter<SetupEvent> for Setup {}

impl Setup {
    pub fn new(
        config: Config,
        can_cancel: bool,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut input = |value: String, placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
        };
        let magnet = input(config.magnet.clone(), "magnet:?xt=urn:btih:…");
        let inpx = input(config.inpx_path.clone(), "Обычно не нужен");
        let url = input(config.server_url.clone(), "http://127.0.0.1:8090");
        let folder = input(config.download_dir.display().to_string(), "Папка для книг");

        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { server::discover() }).await;
            this.update(cx, |this, cx| {
                this.discovered = found;
                cx.notify();
            })
            .ok();
        })
        .detach();

        Self {
            mode: config.server_mode,
            base: config,
            magnet,
            inpx,
            url,
            folder,
            can_cancel,
            error: error.map(Into::into),
            download_mb: server::download_size_mb(),
            discovered: None,
            checking: false,
            check_result: None,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let config = Config {
            server_mode: self.mode,
            server_url: text(&self.url),
            magnet: text(&self.magnet),
            inpx_path: text(&self.inpx),
            download_dir: PathBuf::from(text(&self.folder)),
            ..self.base.clone()
        };
        // A catalogue alone can be browsed without a magnet; a wrong magnet is always an error.
        let problem = if config.magnet.is_empty() && config.inpx_path.is_empty() {
            Some("Вставьте magnet-ссылку библиотеки".to_owned())
        } else if !config.magnet.is_empty() && config.info_hash().is_err() {
            config.info_hash().err().map(|e| e.to_string())
        } else if !config.download_dir.is_absolute() {
            Some("Укажите полный путь к папке для книг".to_owned())
        } else if config.server_mode == ServerMode::Existing {
            Client::new(&config.server_url).err().map(|e| e.to_string())
        } else {
            None
        };
        self.error = problem.map(Into::into);
        if self.error.is_none() {
            cx.emit(SetupEvent::Submit(config));
        }
        cx.notify();
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().to_string();
        self.checking = true;
        self.check_result = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { Client::new(&url)?.echo() }).await;
            this.update(cx, |this, cx| {
                this.checking = false;
                this.check_result = Some(match result {
                    Ok(version) => Ok(format!("Работает, версия {version}").into()),
                    Err(e) => Err(e.to_string().into()),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn pick(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = if folder { self.folder.clone() } else { self.inpx.clone() };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                input.update_in(cx, |input, window, cx| input.set_value(path, window, cx)).ok();
            }
        })
        .detach();
    }

    fn render_server(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let choice = RadioGroup::vertical("server-mode")
            .child("Запускать автоматически в фоне")
            .child("Использовать уже работающий")
            .selected_index(Some((self.mode == ServerMode::Existing) as usize))
            .on_change(cx.listener(|this, index, _, cx| {
                this.mode = if *index == 1 { ServerMode::Existing } else { ServerMode::Managed };
                cx.notify();
            }));

        let details = match self.mode {
            ServerMode::Managed => {
                let install = match self.download_mb {
                    Some(size) => {
                        format!("Сначала будет скачан TorrServe {} с GitHub ({size} МБ). ", server::VERSION)
                    }
                    None => format!("TorrServe {} уже скачан. ", server::VERSION),
                };
                div().text_sm().text_color(muted).child(format!(
                    "{install}Он работает, пока открыт HomeLib, и доступен только с этого компьютера."
                ))
            }
            ServerMode::Existing => v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.url).aria_label("Адрес TorrServe")))
                        .child(
                            Button::new("check")
                                .label("Проверить")
                                .loading(self.checking)
                                .disabled(self.checking)
                                .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                        ),
                )
                .when_some(self.check_result.clone(), |el, result| {
                    let (text, color) = match result {
                        Ok(text) => (text, cx.theme().success),
                        Err(text) => (text, cx.theme().danger),
                    };
                    el.child(div().text_sm().text_color(color).child(text))
                }),
        };

        let offer = self
            .discovered
            .clone()
            .filter(|(url, _)| {
                self.mode == ServerMode::Managed || self.url.read(cx).value().trim() != url.as_str()
            })
            .map(|(url, version)| {
                h_flex()
                    .gap_2()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .child(format!("На этом компьютере уже работает TorrServe {version} ({url})")),
                    )
                    .child(
                        Button::new("use-found").flex_shrink_0().small().label("Использовать его").on_click(
                            cx.listener(move |this, _, window, cx| {
                                let url = url.clone();
                                this.mode = ServerMode::Existing;
                                this.url.update(cx, |input, cx| input.set_value(url, window, cx));
                                this.check(cx);
                            }),
                        ),
                    )
            });

        v_flex().gap_2().child(choice).children(offer).child(details)
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let with_picker =
            |input: &Entity<InputState>, id: &'static str, folder: bool, cx: &mut Context<Self>| {
                h_flex().gap_2().child(div().flex_1().child(Input::new(input))).child(
                    Button::new(id)
                        .label("Выбрать…")
                        .on_click(cx.listener(move |this, _, window, cx| this.pick(folder, window, cx))),
                )
            };
        let inpx = with_picker(&self.inpx, "pick-inpx", false, cx);
        let folder = with_picker(&self.folder, "pick-folder", true, cx);

        let form = Form::vertical()
            .child(
                Field::new()
                    .label("Magnet-ссылка библиотеки")
                    .description("Скачивается только каталог, а затем отдельные книги, не вся раздача.")
                    .child(Input::new(&self.magnet).aria_label("Magnet-ссылка библиотеки")),
            )
            .child(Field::new().label("TorrServe").child(self.render_server(cx)))
            .child(Field::new().label("Папка для книг").child(folder))
            .child(
                Field::new()
                    .label("Свой файл INPX")
                    .description("Исправленный каталог вместо того, что лежит в раздаче.")
                    .child(inpx),
            );

        div().id("setup").size_full().overflow_y_scrollbar().child(
            v_flex()
                .w_full()
                .max_w(px(640.))
                .mx_auto()
                .p_6()
                .gap_5()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(if self.can_cancel {
                    "Настройки"
                } else {
                    "Подключите библиотеку"
                }))
                .children(self.error.clone().map(|error| Alert::error("setup-error", error)))
                .child(form)
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .when(self.can_cancel, |el| {
                            el.child(
                                Button::new("cancel")
                                    .label("Отмена")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Cancel))),
                            )
                        })
                        .child(
                            Button::new("open")
                                .primary()
                                .label(if self.can_cancel {
                                    "Сохранить"
                                } else {
                                    "Открыть библиотеку"
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                        ),
                ),
        )
    }
}
