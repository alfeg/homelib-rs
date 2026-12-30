#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    #[cfg(windows)]
    announce();
    homelib::ui::run();
}

/// Lets the uninstaller see that the application is open. Windows drops the mutex on exit.
#[cfg(windows)]
fn announce() {
    let name: Vec<u16> = "HomeLibRunning\0".encode_utf16().collect();
    // SAFETY: `name` is zero-terminated and outlives the call; no security attributes are passed.
    unsafe { windows_sys::Win32::System::Threading::CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
}
