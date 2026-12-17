//! The tray app (autobot-tray.exe): an icon in the notification area, Ctrl+Space
//! held anywhere records a spoken request, and each request runs as
//! `autobot.exe --voice-stdin --mode <mode>`, the recording piped to it as it
//! is spoken. A notification says what came of it. The menu picks dry run or
//! background mode and quits. The bundled brain starts with the tray app and
//! stops when it quits.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::thread;
use std::time::Duration;

use freefall_client_core::audio::{VoiceEvent, VoiceSource};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_INFOTIP_FLAGS, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW, GetCursorPos,
    GetMessageW, IDI_APPLICATION, LoadIconW, MB_ICONERROR, MB_OK, MENU_ITEM_FLAGS, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MSG, MessageBoxW, PostQuitMessage, RegisterClassW, SetForegroundWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{HSTRING, PCWSTR, w};

use super::mic::PushToTalk;
use crate::brain::{self, StartedBrain};
use crate::tray::{TrayMode, summary};

const WM_TRAY: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const CMD_DRY_RUN: usize = 1;
const CMD_BACKGROUND: usize = 2;
const CMD_QUIT: usize = 3;
/// CREATE_NO_WINDOW: autobot.exe is a console program; no console pops up.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TIP: &str = "Autobot: hold Ctrl+Space and speak";

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static BACKGROUND: AtomicU8 = AtomicU8::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
static BRAIN: Mutex<Option<StartedBrain>> = Mutex::new(None);

fn mode() -> TrayMode {
    if BACKGROUND.load(Ordering::SeqCst) == 1 { TrayMode::Background } else { TrayMode::DryRun }
}

fn window() -> HWND {
    HWND(WINDOW.load(Ordering::SeqCst) as *mut _)
}

fn copy_wide(dst: &mut [u16], text: &str) {
    let mut n = 0;
    for unit in text.encode_utf16().take(dst.len() - 1) {
        dst[n] = unit;
        n += 1;
    }
    dst[n] = 0;
}

fn icon_data() -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window(),
        uID: ICON_ID,
        ..Default::default()
    }
}

/// A notification from the tray icon. Safe to call from any thread.
fn notify(text: &str, warning: bool) {
    let mut data = icon_data();
    data.uFlags = NIF_INFO;
    copy_wide(&mut data.szInfoTitle, "Autobot");
    copy_wide(&mut data.szInfo, text);
    data.dwInfoFlags = if warning { NIIF_WARNING } else { NOTIFY_ICON_INFOTIP_FLAGS(NIIF_INFO.0) };
    // SAFETY: the icon this process added; a failed notification is only lost.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

fn error_box(text: &str) {
    // SAFETY: a modal message box with owned strings.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("Autobot"), MB_OK | MB_ICONERROR);
    }
}

/// Runs the tray app until Quit. Returns the process exit code.
pub fn run() -> i32 {
    let exe = std::env::current_exe().unwrap_or_default();
    let client = exe.with_file_name("autobot.exe");
    if !client.is_file() {
        error_box(&format!("autobot.exe was not found next to the tray app ({}). Reinstall Autobot.", client.display()));
        return 1;
    }
    // SAFETY: a hidden window that owns the tray icon, and its message loop,
    // on this thread.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return 1 };
        let class = w!("AutobotTray");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("Autobot"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                error_box(&format!("Autobot could not start: {e}"));
                return 1;
            }
        };
        WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
        let mut data = icon_data();
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        copy_wide(&mut data.szTip, TIP);
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            error_box("Autobot could not add its icon to the notification area.");
            return 1;
        }

        let worker_exe = exe.clone();
        thread::spawn(move || worker(&worker_exe, &client));

        let mut msg = MSG::default();
        while crate::hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) == crate::hooks::Pumped::Message {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = Shell_NotifyIconW(NIM_DELETE, &icon_data());
    }
    // Stops the brain this app started.
    if let Ok(mut b) = BRAIN.lock() {
        b.take();
    }
    0
}

/// Starts the brain, then waits for Ctrl+Space recordings and runs each one.
fn worker(exe: &Path, client: &Path) {
    let url = match freefall_client_core::runner::parse_args(&[]) {
        Ok(a) => a.brain,
        Err(e) => return notify(&e, true),
    };
    let addr = freefall_client_core::transport::loopback_addr(&url).ok();
    if addr.is_some_and(|a| !brain::listening(a)) {
        notify("Starting Autobot. This can take up to a minute the first time.", false);
    }
    match brain::ensure(&url, exe, brain::START_WAIT) {
        Ok(started) => {
            if let Ok(mut b) = BRAIN.lock() {
                *b = started;
            }
        }
        Err(e) => return notify(&format!("The brain did not start: {e}"), true),
    }
    let mut ptt = match PushToTalk::start(false) {
        Ok(p) => p,
        Err(e) => return notify(&e, true),
    };
    notify("Ready. Hold Ctrl+Space, say what to do, then let go. Esc twice stops a task.", false);
    loop {
        match ptt.next(Duration::from_millis(500)) {
            Ok(VoiceEvent::Idle) | Ok(VoiceEvent::End) => {}
            Ok(VoiceEvent::Chunk(first)) => one_request(first, &mut ptt, client),
            Err(e) => {
                notify(&e, true);
                if e == "push to talk stopped" {
                    return;
                }
            }
        }
    }
}

/// Drains the rest of a recording that will not be used.
fn skip_recording(ptt: &mut PushToTalk) {
    while let Ok(VoiceEvent::Chunk(_) | VoiceEvent::Idle) = ptt.next(Duration::from_secs(1)) {}
}

fn one_request(first: Vec<u8>, ptt: &mut PushToTalk, client: &Path) {
    if BUSY.load(Ordering::SeqCst) {
        skip_recording(ptt);
        return notify("Still working on the last request. Press Esc twice to stop it.", true);
    }
    let mut child = match spawn_client(client) {
        Ok(c) => c,
        Err(e) => {
            skip_recording(ptt);
            return notify(&e, true);
        }
    };
    BUSY.store(true, Ordering::SeqCst);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out = thread::spawn(move || lines(stdout));
    let err = thread::spawn(move || lines(stderr));
    let streamed = match child.stdin.take() {
        Some(mut stdin) => stream(&mut stdin, first, ptt),
        None => Err("cannot send the recording to autobot.exe".into()),
    };
    if let Err(e) = streamed {
        let _ = child.kill();
        let _ = child.wait();
        BUSY.store(false, Ordering::SeqCst);
        return notify(&e, true);
    }
    notify("Heard you, working on it.", false);
    thread::spawn(move || {
        let ok = child.wait().map(|s| s.success()).unwrap_or(false);
        let out = out.join().unwrap_or_default();
        let err = err.join().unwrap_or_default();
        BUSY.store(false, Ordering::SeqCst);
        notify(&summary(ok, &out, &err), !ok);
    });
}

/// Writes the recording to autobot.exe as it arrives; closing stdin (when this
/// returns) ends the request.
fn stream(stdin: &mut impl Write, first: Vec<u8>, ptt: &mut PushToTalk) -> Result<(), String> {
    let gone = |e: std::io::Error| format!("autobot.exe stopped while you were speaking ({e})");
    stdin.write_all(&first).map_err(gone)?;
    loop {
        match ptt.next(Duration::from_secs(5))? {
            VoiceEvent::Chunk(c) => stdin.write_all(&c).map_err(gone)?,
            VoiceEvent::Idle => {}
            VoiceEvent::End => return stdin.flush().map_err(gone),
        }
    }
}

fn spawn_client(client: &Path) -> Result<Child, String> {
    Command::new(client)
        .args(["--voice-stdin", "--mode", mode().arg()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", client.display()))
}

fn lines(stream: Option<impl Read>) -> Vec<String> {
    match stream {
        Some(s) => BufReader::new(s).lines().map_while(Result::ok).collect(),
        None => Vec::new(),
    }
}

fn menu_flags(checked: bool) -> MENU_ITEM_FLAGS {
    if checked { MF_STRING | MF_CHECKED } else { MF_STRING }
}

/// The right-click menu. Returns the chosen command, or 0.
unsafe fn show_menu(hwnd: HWND) -> usize {
    // SAFETY: a popup menu created, shown and destroyed here.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        let background = mode() == TrayMode::Background;
        let _ = AppendMenuW(menu, menu_flags(!background), CMD_DRY_RUN, w!("Dry run: show what it would do"));
        let _ = AppendMenuW(menu, menu_flags(background), CMD_BACKGROUND, w!("Background: act inside apps"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit Autobot"));
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu stays open when clicked away from.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, at.x, at.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by Windows on this thread for our own window.
    unsafe {
        match msg {
            WM_TRAY => {
                let event = (lparam.0 & 0xFFFF) as u32;
                if event == WM_RBUTTONUP || event == WM_LBUTTONUP || event == WM_CONTEXTMENU {
                    match show_menu(hwnd) {
                        CMD_DRY_RUN => {
                            BACKGROUND.store(0, Ordering::SeqCst);
                            notify("Dry run: Autobot shows what it would do and touches nothing.", false);
                        }
                        CMD_BACKGROUND => {
                            BACKGROUND.store(1, Ordering::SeqCst);
                            notify("Background: Autobot acts inside apps without moving your pointer.", false);
                        }
                        CMD_QUIT => PostQuitMessage(0),
                        _ => {}
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

