//! Push to talk on Windows: Ctrl+Space (a hotkey registered by this thread,
//! so the keys do not reach the app in front) starts recording from the
//! default microphone; letting go of Space ends it.
//!
//! WASAPI runs in shared mode with automatic format conversion, asked for
//! PCM16 24 kHz mono, the brain's format. [`freefall_client_core::audio`]
//! cuts it into 100 ms chunks and caps a recording at two minutes. The
//! recorder runs on a thread of its own (COM objects stay on it); the session
//! reads it as a [`VoiceSource`].

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use freefall_client_core::audio::{BRAIN_RATE, Downmixer, VoiceEvent, VoiceSource};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT};

const HOTKEY_ID: i32 = 0x4646; // "FF"
/// One second of buffer in 100 ns units.
const BUFFER_HNS: i64 = 10_000_000;
const POLL: Duration = Duration::from_millis(10);

/// The push-to-talk recorder. Dropping it stops the thread and frees the
/// hotkey.
pub struct PushToTalk {
    rx: Receiver<Result<VoiceEvent, String>>,
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl PushToTalk {
    /// Registers Ctrl+Space. `once`: stop after the first recording (the
    /// command line); otherwise record every time the keys are pressed (the
    /// tray app).
    pub fn start(once: bool) -> Result<Self, String> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        let handle = thread::Builder::new()
            .name("freefall-push-to-talk".into())
            .spawn(move || recorder_thread(once, tx, ready_tx))
            .map_err(|e| format!("push to talk thread: {e}"))?;
        let thread_id = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "push to talk did not start".to_string())??;
        Ok(PushToTalk { rx, thread_id, handle: Some(handle) })
    }
}

impl VoiceSource for PushToTalk {
    fn next(&mut self, timeout: Duration) -> Result<VoiceEvent, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => Ok(VoiceEvent::Idle),
            Err(RecvTimeoutError::Disconnected) => Err("push to talk stopped".into()),
        }
    }
}

impl Drop for PushToTalk {
    fn drop(&mut self) {
        // SAFETY: posting to a thread id this struct created; harmless if it
        // already exited.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, Default::default(), Default::default());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn recorder_thread(once: bool, tx: Sender<Result<VoiceEvent, String>>, ready: Sender<Result<u32, String>>) {
    // SAFETY: a COM apartment and a hotkey for this thread only, both released
    // before it returns.
    unsafe {
        if let Err(e) = CoInitializeEx(None, COINIT_MULTITHREADED).ok() {
            let _ = ready.send(Err(format!("COM: {e}")));
            return;
        }
        if let Err(e) = RegisterHotKey(None, HOTKEY_ID, MOD_CONTROL | MOD_NOREPEAT, VK_SPACE.0 as u32) {
            let _ = ready.send(Err(format!(
                "Ctrl+Space is taken by another app ({e}); close it or change its shortcut"
            )));
            CoUninitialize();
            return;
        }
        let _ = ready.send(Ok(GetCurrentThreadId()));
        'outer: loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                if msg.message == WM_HOTKEY && msg.wParam.0 as i32 == HOTKEY_ID {
                    let result = record_while_held(&tx);
                    let sent = match result {
                        Ok(()) => tx.send(Ok(VoiceEvent::End)),
                        Err(e) => tx.send(Err(e)),
                    };
                    if sent.is_err() || once {
                        break 'outer;
                    }
                }
            }
            thread::sleep(POLL);
        }
        let _ = UnregisterHotKey(None, HOTKEY_ID);
        CoUninitialize();
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("microphone ({what}): {e}")
}

/// True while Space is physically down.
fn space_held() -> bool {
    // SAFETY: reads key state only.
    unsafe { (GetAsyncKeyState(VK_SPACE.0 as i32) as u16 & 0x8000) != 0 }
}

/// Records from the default microphone until Space goes up or the cap is
/// reached, sending each 100 ms chunk as it fills.
unsafe fn record_while_held(tx: &Sender<Result<VoiceEvent, String>>) -> Result<(), String> {
    // SAFETY: plain WASAPI calls on this thread's COM apartment; every buffer
    // from GetBuffer is released before the next call.
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(err("devices"))?;
        let device = devices
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(|_| "no microphone: plug one in or turn it on in Windows sound settings".to_string())?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(err("open"))?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: BRAIN_RATE,
            nAvgBytesPerSec: BRAIN_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                &format,
                None,
            )
            .map_err(|e| {
                format!("microphone access refused or busy ({e}); allow desktop apps in Settings > Privacy > Microphone")
            })?;
        let capture: IAudioCaptureClient = client.GetService().map_err(err("capture"))?;
        let mut mix = Downmixer::new(BRAIN_RATE, 1)?;
        client.Start().map_err(err("start"))?;
        let result = (|| -> Result<(), String> {
            loop {
                loop {
                    let frames = capture.GetNextPacketSize().map_err(err("read"))?;
                    if frames == 0 {
                        break;
                    }
                    let mut data = std::ptr::null_mut();
                    let mut count = 0u32;
                    let mut flags = 0u32;
                    capture
                        .GetBuffer(&mut data, &mut count, &mut flags, None, None)
                        .map_err(err("read"))?;
                    let samples: Vec<i16> = if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                        vec![0; count as usize]
                    } else {
                        std::slice::from_raw_parts(data as *const i16, count as usize).to_vec()
                    };
                    capture.ReleaseBuffer(count).map_err(err("read"))?;
                    mix.push_i16(&samples);
                }
                for chunk in mix.take_chunks() {
                    tx.send(Ok(VoiceEvent::Chunk(chunk))).map_err(|_| "session gone".to_string())?;
                }
                if !space_held() || mix.full() {
                    return Ok(());
                }
                thread::sleep(POLL);
            }
        })();
        let _ = client.Stop();
        result?;
        if let Some(last) = mix.finish() {
            tx.send(Ok(VoiceEvent::Chunk(last))).map_err(|_| "session gone".to_string())?;
        }
        Ok(())
    }
}
