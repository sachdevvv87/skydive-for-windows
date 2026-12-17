//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|drive] [--private NAME] [--seconds N]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A headless client denies every confirmation.

use std::time::{Duration, Instant};

use crate::audio::{VoiceEvent, VoiceSource};
use crate::backend::Backends;
use crate::fakes;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::session::{Client, ClientConfig, UserMonitor};
use crate::transport::{Transport, WsTransport};

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    /// Speak the request: push to talk (Ctrl+Space) instead of `--text`.
    pub voice: bool,
    /// Read the spoken request as raw PCM16 24 kHz mono from stdin (the tray
    /// app records it and pipes it here).
    pub voice_stdin: bool,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    /// `--drive-consented`: the user allowed real mouse and keyboard control
    /// (the tray app's prompt). Drive mode is refused without it.
    pub drive_consented: bool,
    /// The brain's owner token, passed on by the app that started the brain
    /// (never a flag: the tray app sets it in this process's environment).
    pub owner_token: Option<String>,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        voice: false,
        voice_stdin: false,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        drive_consented: false,
        owner_token: None,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--voice" => a.voice = true,
            "--voice-stdin" => a.voice_stdin = true,
            "--drive-consented" => a.drive_consented = true,
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Drive needs the user's yes, given in the tray app's prompt, and a
    // brain that grants it (the brain the tray app started, which this run
    // proves it owns, or one whose config sets drive_allowed). Still to run
    // on a real Windows desktop: the #55 review's drive fixes (held keys
    // released on Esc twice, takeover, a cut-short SendInput; takeover while
    // a batch runs; Private mode refusing points outside the target). All are
    // built and tested with fakes.
    if a.mode == Mode::Drive && !a.drive_consented {
        return Err("drive mode moves your real mouse and keyboard: turn it on from the Autobot tray menu, which asks you first".into());
    }
    if [a.voice, a.voice_stdin, a.text.is_some()].iter().filter(|x| **x).count() > 1 {
        return Err("use one of --text, --voice or --voice-stdin".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

pub const USAGE: &str =
    "usage: --fake [--brain URL] [--text TEXT | --voice | --voice-stdin] [--mode dry-run|background|guide|drive --drive-consented] [--private NAME] [--seconds N]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const TASK_TIMEOUT: &str = "timed out before the task ended";

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    exit_code(run_with_output(client_name, &a, backends, RunHooks::fake(), |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    output: impl FnMut(String),
) -> Result<(), String> {
    run_request(client_name, a, backends, hooks, Request::Text(a.text.as_deref()), output)
}

/// [`run_with_output`] where the request is spoken: the client streams the
/// push-to-talk recording from `voice` and the brain transcribes it.
pub fn run_voice_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    voice: &mut dyn VoiceSource,
    output: impl FnMut(String),
) -> Result<(), String> {
    run_request(client_name, a, backends, hooks, Request::Voice(voice), output)
}

/// What the user asks for in one run.
pub enum Request<'a> {
    /// Typed text, or `None` for a connection check only.
    Text(Option<&'a str>),
    /// A push-to-talk recording.
    Voice(&'a mut dyn VoiceSource),
}

/// Longest wait for the talk key to be pressed and let go.
pub const VOICE_WAIT: Duration = Duration::from_secs(180);

fn run_request(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    request: Request<'_>,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    let has_task = !matches!(request, Request::Text(None));
    if has_task && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    cfg.drive_consent = a.mode == Mode::Drive && a.drive_consented;
    cfg.owner_token = a.owner_token.clone();
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = WsTransport::connect(&a.brain, Duration::from_secs(5))?;
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(hooks.user_events);
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    let sent = c.capture_once()?;
    for line in log_lines("capture", c.log.drain(..)) {
        output(line);
    }
    if !sent {
        // A refused first capture (Private-mode plan or guard) used to leave
        // no trace: the run exited 0 with nothing on screen (#793).
        output("first capture sent no frame".into());
    }
    let outcome = match request {
        Request::Text(None) => {
            output("no --text: connection check only".into());
            Ok(())
        }
        Request::Text(Some(text)) => {
            c.send_text(text)?;
            let start = Instant::now();
            wait_for_task(&mut c, Duration::from_secs(a.seconds), || start.elapsed())
        }
        Request::Voice(voice) => {
            output("hold Ctrl+Space and speak, let go to send".into());
            let wait = Instant::now();
            match stream_voice(&mut c, voice, VOICE_WAIT, || wait.elapsed())? {
                true => {
                    output("heard you, planning".into());
                    let start = Instant::now();
                    wait_for_task(&mut c, Duration::from_secs(a.seconds), || start.elapsed())
                }
                false => Ok(()),
            }
        }
    };
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    // Windows Background input refusals, one hint per command (public #900).
    for hint in c.refusal_hints() {
        output(hint);
    }
    // The rest of the session log: capture refusals, brain errors,
    // confirmations and release failures (public #907, #806).
    for line in log_lines("log", c.log.drain(..)) {
        output(line);
    }
    outcome
}

/// Session log lines for the terminal, each with `prefix`. A run whose
/// target stays hidden logs the same refusal on every capture, so repeats
/// in a row print once with a count.
pub fn log_lines(prefix: &str, log: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut runs: Vec<(String, usize)> = Vec::new();
    for line in log {
        match runs.last_mut() {
            Some((last, n)) if *last == line => *n += 1,
            _ => runs.push((line, 1)),
        }
    }
    runs.into_iter()
        .map(|(line, n)| match n {
            1 => format!("{prefix}: {line}"),
            n => format!("{prefix}: {line} (x{n})"),
        })
        .collect()
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`.
/// Sends the recording chunk by chunk, then `input.audio.end`. Returns false
/// when nothing was sent because Esc twice stopped the session; an error
/// when the talk key was never used within `budget`.
fn stream_voice<T: Transport>(
    c: &mut Client<T>,
    voice: &mut dyn VoiceSource,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
) -> Result<bool, String> {
    let mut sent = 0usize;
    loop {
        c.poll_user()?;
        if c.stopped() {
            return Ok(false);
        }
        if elapsed() >= budget {
            return Err("no voice request: the talk key was not used in time".into());
        }
        match voice.next(Duration::from_millis(50))? {
            VoiceEvent::Idle => {}
            VoiceEvent::Chunk(pcm) => {
                c.send_audio(&pcm)?;
                sent += 1;
            }
            VoiceEvent::End if sent == 0 => {
                return Err("no voice request: nothing was recorded".into());
            }
            VoiceEvent::End => {
                c.end_audio()?;
                return Ok(true);
            }
        }
    }
}

fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
) -> Result<(), String> {
    let mut last_frame = Duration::ZERO;
    loop {
        let remaining = budget.saturating_sub(elapsed());
        if remaining.is_zero() {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let event = c.pump(remaining.min(Duration::from_millis(100)))?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(BrainEvent::TaskUpdated(t)) = event {
            match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            }
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        if now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = elapsed();
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_prefix_each_line_and_count_repeats() {
        // public #907: a hidden Private-mode target logs one refusal per
        // capture; the exit print says it once with a count.
        let log = [
            "no frame: NoTargetWindow",
            "no frame: NoTargetWindow",
            "brain error x: y",
            "no frame: NoTargetWindow",
        ];
        assert_eq!(
            log_lines("log", log.map(String::from)),
            [
                "log: no frame: NoTargetWindow (x2)",
                "log: brain error x: y",
                "log: no frame: NoTargetWindow",
            ]
        );
        assert!(log_lines("capture", Vec::new()).is_empty());
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, budget, || clock.next().unwrap_or(budget));
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err());
        let drive = parse_args(&s(&["--mode", "drive", "--drive-consented"])).unwrap();
        assert_eq!((drive.mode, drive.drive_consented), (Mode::Drive, true));
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert_eq!(
            parse_args(&s(&["--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }

    #[test]
    fn a_voice_request_streams_the_recording_then_ends_it() {
        use crate::audio::{ScriptedVoice, VoiceEvent};
        use crate::transport::{Incoming, mem_pair};
        let (client_end, mut brain) = mem_pair();
        let (backends, _) = fakes::backends(None);
        let mut c = Client::new(ClientConfig::new("freefall-windows/0.2"), client_end, backends);
        let mut voice = ScriptedVoice(
            [VoiceEvent::Idle, VoiceEvent::Chunk(vec![0; 4800]), VoiceEvent::Chunk(vec![0; 200]), VoiceEvent::End].into(),
        );
        assert!(stream_voice(&mut c, &mut voice, Duration::from_secs(5), || Duration::ZERO).unwrap());
        let mut audio = 0;
        let mut ended = false;
        while let Some(m) = brain.recv(Duration::from_millis(50)).unwrap() {
            match m {
                Incoming::Binary(_) => audio += 1,
                Incoming::Text(t) => ended |= t.contains("input.audio.end"),
                Incoming::Closed => break,
            }
        }
        assert_eq!((audio, ended), (2, true));

        // Nothing recorded, or the key never pressed in time: no request at all.
        let (client_end, _brain) = mem_pair();
        let mut c = Client::new(ClientConfig::new("freefall-windows/0.2"), client_end, fakes::backends(None).0);
        let mut empty = ScriptedVoice([VoiceEvent::End].into());
        assert!(stream_voice(&mut c, &mut empty, Duration::from_secs(5), || Duration::ZERO).is_err());
        let mut idle = ScriptedVoice([VoiceEvent::Idle].into());
        assert!(stream_voice(&mut c, &mut idle, Duration::from_secs(1), || Duration::from_secs(2)).is_err());
    }
}
