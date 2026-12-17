//! Autobot in the system tray: hold Ctrl+Space anywhere, speak, let go.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    std::process::exit(freefall_windows::win::tray::run());
    #[cfg(not(windows))]
    {
        eprintln!("autobot-tray is a Windows app; it runs on Windows only");
        std::process::exit(2);
    }
}
