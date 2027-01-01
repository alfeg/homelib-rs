//! Which library to open and which TorrServe to use: a wizard until a library is open, then one
//! settings form.
//!
//! Nothing is downloaded from here, and nothing starts before the last button, whose screen
//! lists every download.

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
        stepper::{Stepper, StepperItem},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::core::{
    config::{Config, ServerMode, parse_info_hash},
    library, server,
    torrserve::Client,
};

pub enum SetupEvent {
    Submit(Config),
    Cancel,
}

const STEPS: [&str; 3] = ["Библиотека", "TorrServe", "Подтверждение"];
const SERVER_STEP: usize = 1;
const LAST_STEP: usize = STEPS.len() - 1;

pub enum Mode {
    /// Nothing has been configured yet.
    FirstRun,
    /// Configured, but the library could not be opened or opening it was not approved.
    Resume,
    Settings,
}

pub struct Setup {
    /// The current step of the wizard, `None` for the settings form.
    step: Option<usize>,
    /// Settings this form does not show are carried through unchanged.
    base: Config,
    magnet: Entity<InputState>,
    inpx: Entity<InputState>,
    url: Entity<InputState>,
    folder: Entity<InputState>,
    /// `None` until the user chooses.
    mode: Option<ServerMode>,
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
        mode: Mode,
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
            step: match mode {
                Mode::FirstRun => Some(0),
                Mode::Resume => Some(LAST_STEP),
                Mode::Settings => None,
            },
            mode: (!matches!(mode, Mode::FirstRun)).then_some(config.server_mode),
            base: config,
            magnet,
            inpx,
            url,
            folder,
            error: error.map(Into::into),
            download_mb: server::download_size_mb(),
            discovered: None,
            checking: false,
            check_result: None,
        }
    }

    fn config(&self, cx: &App) -> Config {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        Config {
            server_mode: self.mode.unwrap_or(self.base.server_mode),
            server_url: text(&self.url),
            magnet: text(&self.magnet),
            inpx_path: text(&self.inpx),
            download_dir: PathBuf::from(text(&self.folder)),
            ..self.base.clone()
        }
    }

    /// What is wrong with the given step.
    fn problem(&self, step: usize, config: &Config) -> Option<String> {
        match step {
            // A catalogue alone can be browsed without a magnet; a wrong magnet is always an error.
            0 if config.magnet.is_empty() && config.inpx_path.is_empty() => {
                Some("Вставьте magnet-ссылку библиотеки".to_owned())
            }
            0 => [Some(config.magnet.as_str()).filter(|magnet| !magnet.is_empty()), config.catalog_magnet()]
                .into_iter()
                .flatten()
                .find_map(|magnet| parse_info_hash(magnet).err())
                .map(|e| e.to_string()),
            // Without a torrent no server is used.
            SERVER_STEP if !config.needs_server() => None,
            SERVER_STEP if self.mode.is_none() => Some("Выберите, какой TorrServe использовать".to_owned()),
            SERVER_STEP if config.server_mode == ServerMode::Existing => {
                Client::new(&config.server_url).err().map(|e| e.to_string())
            }
            LAST_STEP if !config.download_dir.is_absolute() => {
                Some("Укажите полный путь к папке для книг".to_owned())
            }
            _ => None,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let config = self.config(cx);
        self.error = (0..STEPS.len()).find_map(|step| self.problem(step, &config)).map(Into::into);
        if self.error.is_none() {
            cx.emit(SetupEvent::Submit(config));
        }
        cx.notify();
    }

    fn next(&mut self, step: usize, cx: &mut Context<Self>) {
        let config = self.config(cx);
        self.error = self.problem(step, &config).map(Into::into);
        cx.notify();
        if self.error.is_some() {
            return;
        }
        if step == SERVER_STEP && config.server_mode == ServerMode::Existing {
            // Moves on once the server has answered.
            self.check(true, cx);
        } else {
            self.go(if !config.needs_server() { LAST_STEP } else { step + 1 }, cx);
        }
    }

    fn back(&mut self, step: usize, cx: &mut Context<Self>) {
        self.go(if !self.config(cx).needs_server() { 0 } else { step - 1 }, cx);
    }

    fn go(&mut self, step: usize, cx: &mut Context<Self>) {
        self.step = Some(step);
        self.error = None;
        cx.notify();
    }

    fn check(&mut self, then_next: bool, cx: &mut Context<Self>) {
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
                if then_next && this.step == Some(SERVER_STEP) && matches!(this.check_result, Some(Ok(_))) {
                    this.go(SERVER_STEP + 1, cx);
                }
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
            .selected_index(self.mode.map(|mode| (mode == ServerMode::Existing) as usize))
            .on_change(cx.listener(|this, index, _, cx| {
                this.mode = Some(if *index == 1 { ServerMode::Existing } else { ServerMode::Managed });
                this.error = None;
                cx.notify();
            }));

        let details = match self.mode {
            None => div(),
            Some(ServerMode::Managed) => {
                let install = match self.download_mb {
                    Some(size) => {
                        format!("Понадобится скачать TorrServe {} с GitHub ({size} МБ). ", server::VERSION)
                    }
                    None => format!("TorrServe {} уже скачан. ", server::VERSION),
                };
                div().text_sm().text_color(muted).child(format!(
                    "{install}Он работает, пока открыт HomeLib, и доступен только с этого компьютера."
                ))
            }
            Some(ServerMode::Existing) => v_flex()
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
                                .on_click(cx.listener(|this, _, _, cx| this.check(false, cx))),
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
                self.mode != Some(ServerMode::Existing) || self.url.read(cx).value().trim() != url.as_str()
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
                                this.mode = Some(ServerMode::Existing);
                                this.error = None;
                                this.url.update(cx, |input, cx| input.set_value(url, window, cx));
                                this.check(false, cx);
                            }),
                        ),
                    )
            });

        v_flex().gap_2().child(choice).children(offer).child(details)
    }

    fn render_picker(&self, folder: bool, cx: &mut Context<Self>) -> Div {
        let (input, id) = if folder { (&self.folder, "pick-folder") } else { (&self.inpx, "pick-inpx") };
        h_flex().gap_2().child(div().flex_1().child(Input::new(input))).child(
            Button::new(id)
                .label("Выбрать…")
                .on_click(cx.listener(move |this, _, window, cx| this.pick(folder, window, cx))),
        )
    }

    /// Everything that happens after the last button, downloads first of all.
    fn plan(&self, config: &Config) -> Vec<String> {
        let mut plan = Vec::new();
        if config.needs_server() {
            plan.push(match (config.server_mode, self.download_mb) {
                (ServerMode::Existing, _) => format!("Подключится к TorrServe {}", config.server_url),
                (ServerMode::Managed, None) => {
                    format!("Будет запускать TorrServe {}, пока открыт HomeLib", server::VERSION)
                }
                (ServerMode::Managed, Some(size)) => format!(
                    "Скачает TorrServe {} с GitHub ({size} МБ) в {} и будет запускать его, пока открыт HomeLib",
                    server::VERSION,
                    server::folder().display(),
                ),
            });
        }
        plan.push(if config.catalog_magnet().is_none() {
            format!("Откроет список книг {}", config.inpx_path)
        } else if library::is_cached(config) {
            "Откроет уже скачанный список книг".to_owned()
        } else {
            "Скачает из раздачи список книг, обычно до 50 МБ".to_owned()
        });
        if !config.magnet.is_empty() {
            plan.push("Будет скачивать книги только по вашей команде, по одной".to_owned());
        }
        plan.push("При следующих запусках будет узнавать на GitHub, нет ли новой версии HomeLib".to_owned());
        plan
    }

    fn render_form(&self, config: &Config, cx: &mut Context<Self>) -> Form {
        let shows = |step| self.step.is_none_or(|current| current == step);
        let mut form = Form::vertical();
        if shows(0) {
            form = form
                .child(
                    Field::new()
                        .label("Magnet-ссылка библиотеки")
                        .description("Скачивается только каталог, а затем отдельные книги, не вся раздача.")
                        .child(Input::new(&self.magnet).aria_label("Magnet-ссылка библиотеки")),
                )
                .child(
                    Field::new()
                        .label("Каталог INPX отдельно")
                        .description("Если каталога нет в самой раздаче: magnet-ссылка другой раздачи или файл на диске.")
                        .child(self.render_picker(false, cx)),
                );
        }
        if shows(SERVER_STEP) {
            let mut field = Field::new().label("TorrServe").child(self.render_server(cx));
            if self.step.is_some() {
                field = field.description("Эта программа читает книги из торрент-раздачи.");
            }
            form = form.child(field);
        }
        if shows(LAST_STEP) {
            form = form.child(Field::new().label("Папка для книг").child(self.render_picker(true, cx)));
        }
        if self.step == Some(LAST_STEP) {
            let plan = self.plan(config).into_iter().map(|line| {
                h_flex()
                    .items_start()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_shrink_0().child("•"))
                    .child(div().flex_1().min_w_0().child(line))
            });
            form =
                form.child(Field::new().label("Что сделает HomeLib").child(v_flex().gap_2().children(plan)));
        }
        form
    }

    fn render_buttons(&self, config: &Config, cx: &mut Context<Self>) -> Div {
        // The last button is the consent to download, so it says so.
        let server =
            config.needs_server() && config.server_mode == ServerMode::Managed && self.download_mb.is_some();
        let list = config.catalog_magnet().is_some() && !library::is_cached(config);
        let (left, right) = match self.step {
            None => (
                Some(
                    Button::new("cancel")
                        .label("Отмена")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SetupEvent::Cancel))),
                ),
                Button::new("save")
                    .label(if server {
                        "Сохранить и скачать TorrServe"
                    } else {
                        "Сохранить"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
            ),
            Some(step) => (
                (step > 0).then(|| {
                    Button::new("back")
                        .label("Назад")
                        .on_click(cx.listener(move |this, _, _, cx| this.back(step, cx)))
                }),
                if step == LAST_STEP {
                    Button::new("open")
                        .label(if server || list {
                            "Скачать и открыть"
                        } else {
                            "Открыть библиотеку"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx)))
                } else {
                    Button::new("next")
                        .label("Далее")
                        .loading(step == SERVER_STEP && self.checking)
                        .disabled(step == SERVER_STEP && self.checking)
                        .on_click(cx.listener(move |this, _, _, cx| this.next(step, cx)))
                },
            ),
        };
        h_flex().justify_end().gap_2().children(left).child(right.primary())
    }
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = self.config(cx);
        let title = if self.step.is_none() { "Настройки" } else { "Настройка HomeLib" };
        let steps = self.step.map(|step| {
            Stepper::new("steps")
                .selected_index(step)
                .items(STEPS.map(|name| StepperItem::new().child(name)))
                .on_click(cx.listener(move |this, index: &usize, _, cx| {
                    // Forward only with the button, which checks the step.
                    if *index < step {
                        this.go(*index, cx);
                    }
                }))
        });

        div().id("setup").size_full().overflow_y_scrollbar().child(
            v_flex()
                .w_full()
                .max_w(rems(40.))
                .mx_auto()
                .p_6()
                .gap_5()
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(title))
                .children(steps)
                .children(self.error.clone().map(|error| Alert::error("setup-error", error)))
                .child(self.render_form(&config, cx))
                .child(self.render_buttons(&config, cx)),
        )
    }
}
