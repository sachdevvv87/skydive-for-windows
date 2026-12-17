//! What the tray app shows, kept apart from Win32 so it can be tested on any
//! OS: which mode a run uses and what the notification says when it ends.

/// The tray menu's two modes. Drive mode (real mouse and keyboard) is not
/// offered until it has its own permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayMode {
    DryRun,
    Background,
}

impl TrayMode {
    pub fn arg(self) -> &'static str {
        match self {
            TrayMode::DryRun => "dry-run",
            TrayMode::Background => "background",
        }
    }
}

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
    }
}
