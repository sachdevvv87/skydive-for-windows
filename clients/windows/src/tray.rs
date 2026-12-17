//! What the tray app shows, kept apart from Win32 so it can be tested on any
//! OS: which mode a run uses and what the notification says when it ends.

/// The tray menu's modes. Drive (real mouse and keyboard) is chosen only
/// after the user says yes to [`DRIVE_PROMPT`], and lasts until the tray app
/// quits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayMode {
    DryRun,
    Background,
    Drive,
}

impl TrayMode {
    pub fn arg(self) -> &'static str {
        match self {
            TrayMode::DryRun => "dry-run",
            TrayMode::Background => "background",
            TrayMode::Drive => "drive",
        }
    }
}

/// How long one spoken request may run, recording included.
pub const REQUEST_SECONDS: u64 = 180;

/// The arguments for one `autobot.exe` run of a spoken request.
pub fn client_args(mode: TrayMode) -> Vec<String> {
    let mut args: Vec<String> = ["--voice-stdin", "--mode", mode.arg(), "--seconds"].map(String::from).into();
    args.push(REQUEST_SECONDS.to_string());
    if mode == TrayMode::Drive {
        args.push("--drive-consented".into());
    }
    args
}

/// The permission prompt shown before Drive mode is turned on.
pub const DRIVE_PROMPT: &str = "Drive mode lets Autobot move your mouse and type with your keyboard in the app in front of you, as if it were you.\n\n\
It still asks before sending, deleting, buying or paying. Press Esc twice at any time to stop it, and keep your hands off the mouse and keyboard while it works.\n\n\
Allow Drive mode until you quit Autobot?";

/// Notification text is capped by Windows at 255 characters (szInfo).
pub const NOTE_MAX: usize = 255;

/// What to tell the user when a run ends: the last thing it printed, or why
/// it failed, cut to fit a notification.
pub fn summary(ok: bool, stdout: &[String], stderr: &[String]) -> String {
    let last = |lines: &[String]| lines.iter().rev().map(|l| l.trim()).find(|l| !l.is_empty()).map(str::to_owned);
    let text = if ok {
        last(stdout).unwrap_or_else(|| "Done.".into())
    } else {
        match last(stderr).or_else(|| last(stdout)) {
            Some(why) => format!("Stopped: {why}"),
            None => "Stopped.".into(),
        }
    };
    cut(&text, NOTE_MAX)
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max - 3).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_finished_run_shows_its_last_line() {
        assert_eq!(summary(true, &v(&["heard you, planning", "Typed hello in Notepad", ""]), &[]), "Typed hello in Notepad");
        assert_eq!(summary(true, &[], &v(&["noise"])), "Done.");
    }

    #[test]
    fn a_failed_run_says_why() {
        assert_eq!(summary(false, &v(&["x"]), &v(&["no microphone"])), "Stopped: no microphone");
        assert_eq!(summary(false, &[], &[]), "Stopped.");
    }

    #[test]
    fn long_text_fits_a_notification() {
        let long = "a".repeat(400);
        let s = summary(true, &[long], &[]);
        assert_eq!(s.chars().count(), NOTE_MAX);
        assert!(s.ends_with("..."));
    }

    #[test]
    fn modes_map_to_client_flags() {
        assert_eq!(TrayMode::DryRun.arg(), "dry-run");
        assert_eq!(TrayMode::Background.arg(), "background");
        assert_eq!(client_args(TrayMode::Background), ["--voice-stdin", "--mode", "background", "--seconds", "180"]);
        assert_eq!(
            client_args(TrayMode::Drive),
            ["--voice-stdin", "--mode", "drive", "--seconds", "180", "--drive-consented"]
        );
    }

    #[test]
    fn the_client_accepts_what_the_tray_sends() {
        for mode in [TrayMode::DryRun, TrayMode::Background, TrayMode::Drive] {
            let a = freefall_client_core::runner::parse_args(&client_args(mode)).unwrap();
            assert_eq!(a.mode.as_str(), mode.arg());
            assert!(a.voice_stdin);
        }
    }
}
