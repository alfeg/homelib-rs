//! Owns the settings, the TorrServe connection and the current screen.

use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, Theme, ThemeMode,
        WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        link::Link,
        notification::Notification,
        progress::Progress as ProgressBar,
        status_bar::StatusBar,
        table::TableState,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{
    DEFAULT_FONT_SIZE,
    about::{self, About},
    browser::{Browser, BrowserEvent},
    journal::panel,
    libraries::{Libraries, LibrariesEvent},
    progress_text, refresh, save_all,
    setup::{self, Setup, SetupEvent},
    table::Books,
};
use crate::core::{
    books,
    catalog::Catalog,
    config::{Config, Library, ServerMode, TEXT_SIZES},
    journal, library,
    progress::Job,
    server::{self, Server},
    update,
};

enum Screen {
    Setup(Entity<Setup>, #[allow(dead_code)] Subscription),
    Libraries(Entity<Libraries>, #[allow(dead_code)] Subscription),
    Loading,
    Library,
    About(Entity<About>, #[allow(dead_code)] Subscription),
}

enum Connection {
    /// Nothing to connect for: the library has no magnet.
    Off,
    Connecting(Job),
    /// TorrServe has to be downloaded, which the user has not agreed to.
    NeedsDownload(u64),
    Ready(Arc<Server>),
    Failed(SharedString),
}

/// Many books being fetched one by one.
struct Batch {
    job: Job,
    /// Taken by the window as they come: the book, its file name and whether it is saved.
    finished: Arc<Mutex<Vec<(u32, String, bool)>>>,
    /// Numbers of books mean something only in the table they came from.
    table: Entity<TableState<Books>>,
    ids: Vec<u32>,
}

pub struct App {
    config: Config,
    screen: Screen,
    connection: Connection,
    /// Whether the user agreed to download TorrServe.
    may_download: bool,
    browser: Option<(Entity<Browser>, Subscription)>,
    /// Opening the library, or refreshing its catalogue.
    job: Job,
    refreshing: bool,
    /// Shown libraries whose catalogues have to be fetched once there is a server.
    missing: Vec<Library>,
    batch: Option<Batch>,
    journal_open: bool,
    /// The state of the journal when it was last drawn.
    journal_version: u64,
    /// Dropping a task abandons its result, so replacing one is enough to supersede it.
    open_task: Option<Task<()>>,
    connect_task: Option<Task<()>>,
    /// A newer version of HomeLib, once one is found.
    update: Option<SharedString>,
    _ticker: Task<()>,
    _quit: Subscription,
}

impl App {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let quit = cx.on_app_quit(|this, _| {
            this.job.cancel();
            this.disconnect();
            async {}
        });
        // Background jobs only write numbers, so while one runs the window is redrawn on a timer.
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(120)).await;
                let alive = this.update(cx, |this, cx| {
                    this.show_finished(cx);
                    let version = journal::version();
                    let changed = std::mem::replace(&mut this.journal_version, version) != version;
                    if this.is_busy() || changed && this.journal_open {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let (config, error) = match Config::load() {
            Ok(config) => (config, None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        let first_run = config.is_none();
        let mut this = Self {
            config: config.unwrap_or_default(),
            screen: Screen::Loading,
            connection: Connection::Off,
            may_download: false,
            browser: None,
            job: Job::default(),
            refreshing: false,
            missing: Vec::new(),
            batch: None,
            journal_open: false,
            journal_version: 0,
            open_task: None,
            connect_task: None,
            update: None,
            _ticker: ticker,
            _quit: quit,
        };
        this.apply_theme(window, cx);
        if first_run {
            this.show_setup_as(setup::Mode::FirstRun, error, window, cx);
        } else {
            this.open(window, cx);
            // Not on first run: nothing goes online before the user agrees to it.
            this.check_for_update(cx);
        }
        this
    }

    fn check_for_update(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async { update::check(update::CURRENT) }).await;
            this.update(cx, |this, cx| match found {
                Ok(version) => {
                    this.update = version.map(Into::into);
                    cx.notify();
                }
                // The library works offline, so this is not worth a message.
                Err(e) => log::info!("update check: {e:#}"),
            })
            .ok();
        })
        .detach();
    }

    fn is_busy(&self) -> bool {
        self.refreshing
            || self.batch.is_some()
            || matches!(self.screen, Screen::Loading)
            || matches!(self.connection, Connection::Connecting(_))
    }

    fn apply_theme(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if self.config.dark { ThemeMode::Dark } else { ThemeMode::Light };
        let size = self.config.text_size.clamp(TEXT_SIZES[0], TEXT_SIZES[TEXT_SIZES.len() - 1]);
        Theme::global_mut(cx).font_size = px(DEFAULT_FONT_SIZE * size as f32 / 100.);
        Theme::change(mode, Some(window), cx);
    }

    fn resize_text(&mut self, larger: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(size) = self.config.next_text_size(larger) else { return };
        self.config.text_size = size;
        self.apply_theme(window, cx);
        self.save_config(window, cx);
        // The table remembers the widths of its columns.
        if let Some((browser, _)) = &self.browser {
            browser.read(cx).table.clone().update(cx, |table, cx| table.refresh(cx));
        }
        cx.notify();
    }

    fn save_config(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.config.save() {
            window.push_notification(Notification::error(format!("{e:#}")), cx);
        }
    }

    fn show_setup(&mut self, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if self.browser.is_some() { setup::Mode::Settings } else { setup::Mode::Resume };
        self.show_setup_as(mode, error, window, cx);
    }

    fn show_setup_as(
        &mut self,
        mode: setup::Mode,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = self.config.clone();
        let setup = cx.new(|cx| Setup::new(config, mode, error, window, cx));
        let events = cx.subscribe_in(&setup, window, |this, _, event, window, cx| match event {
            SetupEvent::Cancel => {
                this.screen = Screen::Library;
                cx.notify();
            }
            SetupEvent::Submit(config) => this.reconfigure(config.clone(), window, cx),
        });
        self.screen = Screen::Setup(setup, events);
        cx.notify();
    }

    fn show_libraries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.config.libraries.clone();
        let page = cx.new(|_| Libraries::new(list));
        let events = cx.subscribe_in(&page, window, |this, _, event, window, cx| {
            this.screen = Screen::Library;
            cx.notify();
            if let LibrariesEvent::Save(libraries) = event
                && this.config.libraries != *libraries
            {
                this.cancel_batch();
                this.config.libraries = libraries.clone();
                this.save_config(window, cx);
                if !this.config.needs_server() {
                    this.disconnect_in_background(cx);
                }
                this.open(window, cx);
            }
        });
        self.screen = Screen::Libraries(page, events);
        cx.notify();
    }

    fn show_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let about = cx.new(|_| About::new(self.update.clone()));
        let events = cx.subscribe_in(&about, window, |this, _, _: &about::Close, _, cx| {
            this.screen = Screen::Library;
            cx.notify();
        });
        self.screen = Screen::About(about, events);
        cx.notify();
    }

    fn reconfigure(&mut self, config: Config, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_batch();
        let old = std::mem::replace(&mut self.config, config);
        self.save_config(window, cx);
        // The form names the download on the button that leads here.
        self.may_download = true;
        let same_server =
            (old.server_mode, &old.server_url) == (self.config.server_mode, &self.config.server_url);
        if !same_server || !self.config.needs_server() {
            self.disconnect_in_background(cx);
        }
        self.open(window, cx);
    }

    /// Opens the configured library: the cached catalogue at once, or the one in the torrent.
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.job.cancel();
        self.job = Job::default();
        self.refreshing = false;
        self.browser = None;
        self.screen = Screen::Loading;
        cx.notify();

        let (config, job) = (self.config.clone(), self.job.clone());
        self.open_task = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = cx.background_spawn(async move { library::open_local(&config, &job) }).await;
            this.update_in(cx, |this, window, cx| {
                let missing = match opened {
                    Ok(opened) => this.show_opened(opened, window, cx),
                    Err(e) => return this.open_failed(e, window, cx),
                };
                this.missing = missing;
                if this.browser.is_none() && this.missing.is_empty() {
                    return;
                }
                match &this.connection {
                    Connection::Ready(server) => this.fetch_missing(server.clone(), window, cx),
                    // Connecting continues with the missing catalogues once the server answers.
                    _ => this.connect(window, cx),
                }
            })
            .ok();
        }));
    }

    /// Shows what could be opened and returns the libraries that have to be fetched.
    fn show_opened(
        &mut self,
        opened: library::Opened,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Library> {
        let library::Opened { catalog, missing, errors } = opened;
        if let Some(catalog) = catalog {
            self.show_library(catalog, window, cx);
        } else if missing.is_empty() {
            self.open_failed(anyhow::anyhow!(errors.join("\n")), window, cx);
            return missing;
        }
        self.tell_errors(errors, window, cx);
        missing
    }

    fn tell_errors(&self, errors: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        for error in errors {
            let message = Notification::error(error).title("Библиотека не открыта").autohide(false);
            window.push_notification(message, cx);
        }
    }

    fn open_failed(&mut self, error: anyhow::Error, window: &mut Window, cx: &mut Context<Self>) {
        self.refreshing = false;
        if self.browser.is_some() {
            window.push_notification(Notification::error(format!("{error:#}")), cx);
            cx.notify();
        } else {
            self.show_setup(Some(format!("{error:#}")), window, cx);
        }
    }

    fn show_library(&mut self, catalog: Catalog, window: &mut Window, cx: &mut Context<Self>) {
        let saved = file_names(&self.config.download_dir);
        let browser = cx.new(|cx| Browser::new(Arc::new(catalog), saved, window, cx));
        let events = cx.subscribe_in(&browser, window, |this, _, event, window, cx| match event {
            BrowserEvent::Save(id) => this.get_book(*id, false, window, cx),
            BrowserEvent::Open(id) => this.get_book(*id, true, window, cx),
            BrowserEvent::Reveal(id) => this.reveal_book(*id, cx),
            BrowserEvent::Libraries => this.show_libraries(window, cx),
            BrowserEvent::SaveAll { title, ids, similar } => {
                this.ask_save_all(title.clone(), ids, *similar, window, cx)
            }
        });
        self.browser = Some((browser, events));
        // The user may have opened the settings while a refresh was running.
        if matches!(self.screen, Screen::Loading) {
            self.screen = Screen::Library;
        }
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.needs_server() || matches!(self.connection, Connection::Ready(_)) {
            return;
        }
        if let Connection::Connecting(job) = &self.connection {
            job.cancel();
        }
        // Also reached when a new version of HomeLib comes with a newer TorrServe.
        if self.config.server_mode == ServerMode::Managed
            && !self.may_download
            && let Some(size) = server::download_size_mb()
        {
            self.connection = Connection::NeedsDownload(size);
            if self.browser.is_none() {
                self.show_setup(None, window, cx);
            }
            cx.notify();
            return;
        }
        // While there is nothing else to show, connecting is the job on the loading screen.
        let job = if self.browser.is_some() { Job::default() } else { self.job.clone() };
        self.connection = Connection::Connecting(job.clone());
        cx.notify();
        let config = self.config.clone();
        self.connect_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { Server::connect(&config, &job) }).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(server) => {
                    let server = Arc::new(server);
                    journal::note(format!("TorrServe {} работает: {}", server.version, server.client.url()));
                    this.connection = Connection::Ready(server.clone());
                    cx.notify();
                    this.fetch_missing(server, window, cx);
                }
                Err(e) => {
                    journal::error(format!("Нет связи с TorrServe\n{e:#}"));
                    this.connection = Connection::Failed(e.to_string().into());
                    if this.browser.is_none() {
                        this.open_failed(e, window, cx);
                    }
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Fetches the catalogues that are not on disk yet, while the others can already be used.
    fn fetch_missing(&mut self, server: Arc<Server>, window: &mut Window, cx: &mut Context<Self>) {
        let missing = std::mem::take(&mut self.missing);
        if missing.is_empty() {
            return;
        }
        if self.browser.is_some() {
            self.job = Job::default();
            self.refreshing = true;
            cx.notify();
        }
        self.fetch(missing, self.config.libraries.clone(), server, window, cx);
    }

    /// Fetches the catalogues of `wanted` and opens `libraries`, which are kept only once that works.
    fn fetch(
        &mut self,
        wanted: Vec<Library>,
        libraries: Vec<Library>,
        server: Arc<Server>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let job = self.job.clone();
        let config = Config { libraries: libraries.clone(), ..self.config.clone() };
        // With nothing else to show the user waits as long as it takes, otherwise the others have their turn.
        let timeout = (config.shown().count() > 1).then_some(Duration::from_secs(600));
        self.open_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut errors = Vec::new();
                    for library in &wanted {
                        let save = server.is_managed();
                        if let Err(e) = library::fetch(library, &server.client, save, timeout, &job) {
                            job.check()?;
                            journal::error(format!(
                                "Не скачан каталог библиотеки {}\nПричина: {e:#}",
                                library.title()
                            ));
                            errors.push((library.title(), e));
                        }
                    }
                    if errors.len() == wanted.len() {
                        // Nothing new to open.
                        let several = timeout.is_some();
                        let text = errors.into_iter().map(|(title, e)| {
                            if several { format!("{title}: {e:#}") } else { format!("{e:#}") }
                        });
                        anyhow::bail!(text.collect::<Vec<_>>().join("\n"));
                    }
                    let mut opened = library::open_local(&config, &job)?;
                    opened.errors.extend(errors.into_iter().map(|(title, e)| format!("{title}: {e:#}")));
                    Ok(opened)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.refreshing = false;
                match result {
                    Ok(opened) => {
                        if this.config.libraries != libraries {
                            this.config.libraries = libraries;
                            this.save_config(window, cx);
                        }
                        this.show_opened(opened, window, cx);
                    }
                    Err(e) => this.open_failed(e, window, cx),
                }
            })
            .ok();
        }));
    }

    /// The shown libraries whose catalogue is in a torrent.
    fn refreshable(&self) -> Vec<Library> {
        self.config.shown().filter(|library| library.catalog_magnet().is_some()).cloned().collect()
    }

    fn ask_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let libraries = self.refreshable();
        if libraries.is_empty() {
            return;
        }
        let app = cx.weak_entity();
        let accept = move |library: Library, magnet: String, window: &mut Window, cx: &mut gpui_kit::App| {
            app.update(cx, |this, cx| this.refresh(library, magnet, window, cx)).ok();
        };
        refresh::ask(libraries, accept, window, cx);
    }

    /// Fetches the catalogue from the torrent while the current one stays usable.
    fn refresh(&mut self, library: Library, magnet: String, window: &mut Window, cx: &mut Context<Self>) {
        let Connection::Ready(server) = &self.connection else { return };
        let server = server.clone();
        let newer = library.with_catalog_magnet(magnet);
        let mut libraries = self.config.libraries.clone();
        let Some(place) = libraries.iter_mut().find(|other| **other == library) else { return };
        *place = newer.clone();
        self.job = Job::default();
        self.refreshing = true;
        self.fetch(vec![newer], libraries, server, window, cx);
        cx.notify();
    }

    /// A torrent nobody shares is searched for without end, so there has to be a way out.
    fn cancel_refresh(&mut self, cx: &mut Context<Self>) {
        self.job.cancel();
        self.open_task = None;
        self.refreshing = false;
        cx.notify();
    }

    fn cancel_loading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.job.cancel();
        self.may_download = false;
        self.open_task = None;
        self.connect_task = None;
        if matches!(self.connection, Connection::Connecting(_)) {
            self.connection = Connection::Off;
        }
        self.show_setup(None, window, cx);
    }

    fn disconnect(&mut self) {
        self.cancel_batch();
        self.connect_task = None;
        match std::mem::replace(&mut self.connection, Connection::Off) {
            Connection::Connecting(job) => job.cancel(),
            Connection::Ready(server) => server.stop(),
            _ => {}
        }
    }

    fn disconnect_in_background(&mut self, cx: &mut Context<Self>) {
        self.cancel_batch();
        if let Connection::Ready(server) = &self.connection {
            let server = server.clone();
            self.connection = Connection::Off;
            cx.background_spawn(async move { server.stop() }).detach();
        } else {
            self.disconnect();
        }
    }

    /// The server to fetch books with, or a message about why there is none.
    fn server_for_books(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Arc<Server>> {
        match &self.connection {
            Connection::Ready(server) => return Some(server.clone()),
            Connection::Connecting(_) => {
                window.push_notification("TorrServe ещё запускается, попробуйте через несколько секунд", cx);
            }
            Connection::Off => window.push_notification(NO_MAGNET, cx),
            Connection::NeedsDownload(_) => {
                window.push_notification(
                    "Чтобы скачивать книги, нужен TorrServe. Скачать его можно внизу окна",
                    cx,
                );
            }
            Connection::Failed(error) => {
                window.push_notification(Notification::error(error.clone()), cx);
            }
        }
        None
    }

    /// Names what is about to be fetched and starts when the user agrees.
    fn ask_save_all(
        &mut self,
        title: String,
        ids: &[u32],
        similar: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.batch.is_some() {
            window.push_notification("Книги уже скачиваются. Дождитесь конца или отмените внизу окна", cx);
            return;
        }
        let Some((browser, _)) = &self.browser else { return };
        if self.server_for_books(window, cx).is_none() {
            return;
        }
        let browser = browser.read(cx);
        let (catalog, table) = (browser.catalog().clone(), browser.table.clone());
        let delegate = table.read(cx).delegate();
        let mut bytes = 0;
        let mut wanted = Vec::new();
        let mut unavailable = 0;
        for &id in ids {
            let book = catalog.book(id);
            if book.magnet().is_empty() {
                unavailable += 1;
                continue;
            }
            let request = books::Request::new(&book);
            if !delegate.saved.contains(&request.file_name) && !delegate.fetching.contains(&id) {
                bytes += book.size();
                wanted.push((id, request));
            }
        }
        if wanted.is_empty() {
            let text =
                if unavailable > 0 { NO_MAGNET } else { "Все эти книги уже скачаны" };
            window.push_notification(text, cx);
            return;
        }
        let plan = save_all::Plan {
            title: title.into(),
            count: wanted.len(),
            bytes,
            skipped: ids.len() - unavailable - wanted.len(),
            similar,
            folder: self.config.download_dir.display().to_string().into(),
        };
        let app = cx.weak_entity();
        // The dialog can outlive one click, but the books are fetched once.
        let wanted = std::cell::RefCell::new(wanted);
        let accept = move |window: &mut Window, cx: &mut gpui_kit::App| {
            let wanted = wanted.take();
            app.update(cx, |this, cx| this.save_all(wanted, table.clone(), window, cx)).ok();
        };
        save_all::ask(plan, accept, window, cx);
    }

    fn save_all(
        &mut self,
        wanted: Vec<(u32, books::Request)>,
        table: Entity<TableState<Books>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if wanted.is_empty() || self.batch.is_some() {
            return;
        }
        let Some(server) = self.server_for_books(window, cx) else { return };
        let (ids, requests): (Vec<u32>, Vec<_>) = wanted.into_iter().unzip();
        table.update(cx, |table, cx| {
            table.delegate_mut().fetching.extend(&ids);
            cx.notify();
        });
        let job = Job::default();
        job.stage("Скачивание книг");
        let finished = Arc::new(Mutex::new(Vec::new()));
        self.batch = Some(Batch { job: job.clone(), finished: finished.clone(), table, ids: ids.clone() });
        cx.notify();

        let folder = self.config.download_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (worker, cancel) = (server.clone(), job.clone());
            let (result, alive) = cx
                .background_spawn(async move {
                    let result = books::download_all(&folder, &worker, &requests, &job, |i, saved| {
                        finished.lock().unwrap().push((ids[i], requests[i].file_name.clone(), saved));
                    });
                    let failed = !matches!(&result, Ok(outcome) if !outcome.stopped);
                    (result, !failed || job.is_cancelled() || worker.is_alive())
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.show_finished(cx);
                if let Some(batch) = this.batch.take() {
                    batch.table.update(cx, |table, cx| {
                        let fetching = &mut table.delegate_mut().fetching;
                        batch.ids.iter().for_each(|id| {
                            fetching.remove(id);
                        });
                        cx.notify();
                    });
                }
                let current = matches!(&this.connection, Connection::Ready(s) if Arc::ptr_eq(s, &server));
                if !alive && current {
                    this.connection = Connection::Failed("TorrServe перестал отвечать".into());
                }
                cx.notify();
                let failed = !matches!(&result, Ok(outcome) if outcome.error.is_none());
                if let Some(message) = save_all::report(&result, cancel.is_cancelled()) {
                    let message = if failed { this.with_details(message, cx) } else { message };
                    window.push_notification(message, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Marks the books that were fetched since the last time.
    fn show_finished(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = &self.batch else { return };
        let finished = std::mem::take(&mut *batch.finished.lock().unwrap());
        if finished.is_empty() {
            return;
        }
        // The catalogue may have been updated meanwhile, and the new table shows the same files.
        let current = self.browser.as_ref().map(|(browser, _)| browser.read(cx).table.clone());
        batch.table.update(cx, |table, cx| {
            finished.iter().for_each(|(id, ..)| {
                table.delegate_mut().fetching.remove(id);
            });
            cx.notify();
        });
        for table in current.into_iter().chain([batch.table.clone()]) {
            table.update(cx, |table, cx| {
                let saved = finished.iter().filter(|(.., saved)| *saved).map(|(_, name, _)| name.clone());
                table.delegate_mut().saved.extend(saved);
                cx.notify();
            });
        }
    }

    /// The batch itself ends once the book being fetched is dropped.
    fn cancel_batch(&self) {
        if let Some(batch) = &self.batch {
            batch.job.cancel();
            // A request to a slow torrent is not interrupted, which can take a minute or two.
            batch.job.stage("Останавливается");
        }
    }

    /// Fetches the book unless it is already saved, then opens it if asked to.
    fn get_book(&mut self, id: u32, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((browser, _)) = &self.browser else { return };
        let browser = browser.clone();
        let catalog = browser.read(cx).catalog().clone();
        let request = books::Request::new(&catalog.book(id));
        let path = self.config.download_dir.join(&request.file_name);
        if path.is_file() {
            if open {
                cx.open_with_system(&path);
            }
            return;
        }
        if request.magnet.is_empty() {
            window.push_notification(NO_MAGNET, cx);
            return;
        }
        let Some(server) = self.server_for_books(window, cx) else { return };
        let table = browser.read(cx).table.clone();
        let started = table.update(cx, |table, cx| {
            cx.notify();
            table.delegate_mut().fetching.insert(id)
        });
        if !started {
            return;
        }
        let folder = self.config.download_dir.clone();
        let (file_name, library) = (request.file_name.clone(), request.library.clone());
        cx.spawn_in(window, async move |this, cx| {
            let worker = server.clone();
            let result = cx
                .background_spawn(async move {
                    books::download(&folder, &worker, &request, &Job::default())
                        .map_err(|e| (e, worker.is_alive()))
                })
                .await;
            table.update(cx, |table, cx| {
                table.delegate_mut().fetching.remove(&id);
                if result.is_ok() {
                    table.delegate_mut().saved.insert(file_name);
                }
                cx.notify();
            });
            this.update_in(cx, |this, window, cx| match result {
                Ok(path) if open => cx.open_with_system(&path),
                Ok(_) => {}
                Err((e, alive)) => {
                    let message =
                        format!("{e:#}\nБиблиотека: {library}\nНажмите, чтобы увидеть подробности в журнале");
                    let current = matches!(&this.connection, Connection::Ready(s) if Arc::ptr_eq(s, &server));
                    if !alive && current {
                        this.connection = Connection::Failed("TorrServe перестал отвечать".into());
                        cx.notify();
                    }
                    window.push_notification(
                        this.with_details(Notification::error(message).title("Книга не скачана"), cx),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    /// Stays until it is closed. A click opens the journal.
    fn with_details(&self, message: Notification, cx: &mut Context<Self>) -> Notification {
        let app = cx.weak_entity();
        message.autohide(false).on_click(move |_, _, cx| {
            app.update(cx, |this, cx| {
                this.journal_open = true;
                cx.notify();
            })
            .ok();
        })
    }

    fn reveal_book(&mut self, id: u32, cx: &mut Context<Self>) {
        if let Some((browser, _)) = &self.browser {
            let name = books::file_name(&browser.read(cx).catalog().book(id));
            cx.reveal_path(&self.config.download_dir.join(name));
        }
    }

    fn render_loading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self.job.snapshot();
        let text = if progress.stage.is_empty() {
            "Открываем библиотеку…".into()
        } else {
            progress_text(&progress)
        };
        v_flex().size_full().items_center().justify_center().child(
            v_flex()
                .w(px(420.))
                .gap_4()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Открываем библиотеку"))
                .child(
                    ProgressBar::new("loading")
                        .accessibility_label("Открытие библиотеки")
                        .loading(progress.percent().is_none())
                        .value(progress.percent().unwrap_or(0.)),
                )
                .child(div().text_sm().text_color(cx.theme().muted_foreground).child(text))
                .child(
                    h_flex().child(
                        Button::new("cancel-loading")
                            .label("Отмена")
                            .on_click(cx.listener(|this, _, window, cx| this.cancel_loading(window, cx))),
                    ),
                ),
        )
    }

    fn render_library(&self, browser: &Entity<Browser>, cx: &mut Context<Self>) -> Div {
        let (text, color, failed) = match &self.connection {
            Connection::Off => ("Только каталог, без скачивания".into(), cx.theme().muted_foreground, false),
            Connection::Connecting(job) => {
                (progress_text(&job.snapshot()), cx.theme().muted_foreground, false)
            }
            Connection::NeedsDownload(_) => {
                ("Для скачивания книг нужен TorrServe".into(), cx.theme().muted_foreground, false)
            }
            Connection::Ready(server) => {
                let kind =
                    if server.is_managed() { "работает в фоне" } else { "внешний" };
                (format!("TorrServe {}, {kind}", server.version), cx.theme().muted_foreground, false)
            }
            Connection::Failed(error) => (error.to_string(), cx.theme().danger, true),
        };
        let read = browser.read(cx);
        let mut left = read.summary();
        match &read.catalog().sources[..] {
            [source] if source.version.is_empty() => {}
            [source] => left = format!("{left}  ·  каталог {}", source.version),
            sources => left = format!("{left}  ·  библиотек: {}", sources.len()),
        }
        if let Some(batch) = &self.batch {
            left = progress_text(&batch.job.snapshot());
        }
        if self.refreshing {
            left = progress_text(&self.job.snapshot());
        }
        let dark = self.config.dark;
        let ready = matches!(self.connection, Connection::Ready(_));

        let status = StatusBar::new()
            .left(div().truncate().child(left))
            .when_some(self.batch.as_ref(), |bar, batch| {
                bar.left(
                    Button::new("cancel-batch")
                        .ghost()
                        .xsmall()
                        .label("Остановить")
                        .disabled(batch.job.is_cancelled())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_batch();
                            cx.notify();
                        })),
                )
            })
            .when(self.batch.is_none() || failed, |bar| {
                bar.right(div().max_w(px(560.)).truncate().text_color(color).child(text))
            })
            .when(failed, |bar| {
                bar.right(
                    Button::new("reconnect")
                        .ghost()
                        .xsmall()
                        .label("Повторить")
                        .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                )
            })
            .when_some(
                match self.connection {
                    Connection::NeedsDownload(size) => Some(size),
                    _ => None,
                },
                |bar, size| {
                    bar.right(
                        Button::new("install")
                            .outline()
                            .xsmall()
                            .label(format!("Скачать TorrServe ({size} МБ)"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.may_download = true;
                                this.connect(window, cx);
                            })),
                    )
                },
            )
            .when_some(self.update.clone(), |bar, version| {
                bar.right(Link::new("update").href(update::PAGE).child(format!("Доступна версия {version}")))
            })
            .right(
                Button::new("refresh")
                    .ghost()
                    .xsmall()
                    .label("Обновить каталог")
                    .tooltip("Скачать каталог из новой раздачи или заново из этой")
                    .loading(self.refreshing)
                    .disabled(!ready || self.refreshing || self.refreshable().is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.ask_refresh(window, cx))),
            )
            .when(self.refreshing, |bar| {
                bar.right(
                    Button::new("cancel-refreshing")
                        .ghost()
                        .xsmall()
                        .label("Отмена")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_refresh(cx))),
                )
            })
            .right(
                Button::new("toggle-journal")
                    .ghost()
                    .xsmall()
                    .label("Журнал")
                    .tooltip("Что скачивалось, откуда и что не получилось")
                    .selected(self.journal_open)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.journal_open = !this.journal_open;
                        cx.notify();
                    })),
            )
            .right(
                Button::new("smaller-text")
                    .ghost()
                    .xsmall()
                    .label("А−")
                    .tooltip("Уменьшить текст")
                    .accessibility_label("Уменьшить текст")
                    .disabled(self.config.next_text_size(false).is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.resize_text(false, window, cx))),
            )
            .right(
                Button::new("larger-text")
                    .ghost()
                    .xsmall()
                    .label("А+")
                    .tooltip("Увеличить текст")
                    .accessibility_label("Увеличить текст")
                    .disabled(self.config.next_text_size(true).is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.resize_text(true, window, cx))),
            )
            .right(
                Button::new("theme")
                    .ghost()
                    .xsmall()
                    .icon(if dark { IconName::Sun } else { IconName::Moon })
                    .tooltip(if dark { "Светлая тема" } else { "Тёмная тема" })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.config.dark = !this.config.dark;
                        this.apply_theme(window, cx);
                        this.save_config(window, cx);
                        cx.notify();
                    })),
            )
            .right(
                Button::new("settings")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Settings)
                    .tooltip("Настройки")
                    .on_click(cx.listener(|this, _, window, cx| this.show_setup(None, window, cx))),
            )
            .right(
                Button::new("about")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Info)
                    .tooltip("О программе")
                    .on_click(cx.listener(|this, _, window, cx| this.show_about(window, cx))),
            );
        let journal = self.journal_open.then(|| {
            let close = cx.listener(|this, _: &ClickEvent, _, cx| {
                this.journal_open = false;
                cx.notify();
            });
            panel(close, cx)
        });
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().overflow_hidden().child(browser.clone()))
            .children(journal)
            .child(status)
    }
}

const NO_MAGNET: &str = "У библиотеки этой книги нет magnet-ссылки, поэтому доступен только каталог";

/// Names of the files already in the download folder.
fn file_names(folder: &Path) -> HashSet<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.filter_map(|entry| entry.file_name().into_string().ok()).collect()
}

impl Render for App {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match (&self.screen, &self.browser) {
            (Screen::Setup(setup, _), _) => setup.clone().into_any_element(),
            (Screen::Libraries(page, _), _) => page.clone().into_any_element(),
            (Screen::About(about, _), _) => about.clone().into_any_element(),
            (Screen::Library, Some((browser, _))) => {
                let browser = browser.clone();
                self.render_library(&browser, cx).into_any_element()
            }
            _ => self.render_loading(cx).into_any_element(),
        };
        div().size_full().bg(cx.theme().background).text_color(cx.theme().foreground).child(content)
    }
}
