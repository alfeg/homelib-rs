//! The window. Views own their state here and hand blocking work to [`crate::core`].

mod about;
mod app;
mod browser;
mod journal;
mod libraries;
mod refresh;
mod save_all;
mod setup;
mod table;

use gpui_kit::{
    component::{ActiveTheme as _, input::InputState},
    *,
};

pub fn run() {
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        gpui_kit::component::set_locale("ru");
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("HomeLib".into()), ..Default::default() }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(820.)),
                cx,
            ))),
            window_min_size: Some(size(px(860.), px(520.))),
            // Linux finds the icon by this name, see installer/linux/install.sh.
            app_id: cfg!(target_os = "linux").then(|| "io.github.alfeg.homelib".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| app::App::new(window, cx)))
            .detach_and_log_err(cx);
    });
}

/// Pixels that grow with the text, for the places that do not take `rems`.
fn scaled(pixels: f32, cx: &App) -> Pixels {
    px(pixels) * (cx.theme().font_size / px(DEFAULT_FONT_SIZE))
}

/// Size of the text at 100%.
const DEFAULT_FONT_SIZE: f32 = 16.;

/// `684652` to `684 652`.
fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('\u{a0}');
        }
        out.push(digit);
    }
    out
}

fn progress_text(progress: &crate::core::progress::Progress) -> String {
    let megabytes = |bytes: u64| format!("{:.1}", bytes as f64 / 1e6);
    match (progress.bytes, progress.total) {
        (_, 0) => format!("{}…", progress.stage),
        (true, total) => {
            format!("{}: {} из {} МБ", progress.stage, megabytes(progress.done), megabytes(total))
        }
        (false, total) => {
            format!("{}: {} из {}", progress.stage, grouped(progress.done as usize), grouped(total as usize))
        }
    }
}

/// Lets the user choose a file or a folder and puts its path into `input`.
fn pick_path(input: Entity<InputState>, folder: bool, window: &mut Window, cx: &mut gpui_kit::App) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: !folder,
        directories: folder,
        multiple: false,
        prompt: None,
    });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                let path = path.display().to_string();
                input.update_in(cx, |input, window, cx| input.set_value(path, window, cx)).ok();
            }
        })
        .detach();
}
