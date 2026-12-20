//! Command line flags of the background process.

use std::ffi::OsString;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Args {
    /// Started at logon: exit silently when another instance owns the pipe.
    pub background: bool,
    /// No tray icon and no balloon notifications (tests).
    pub no_tray: bool,
    /// Never launch `sluice-window.exe` (tests).
    pub no_window: bool,
}

impl Args {
    /// The flags for the version that takes over. It starts quietly whatever this one did.
    pub fn for_next(&self) -> Vec<&'static str> {
        let mut flags = vec!["--background"];
        if self.no_tray {
            flags.push("--no-tray");
        }
        if self.no_window {
            flags.push("--no-window");
        }
        flags
    }

    pub fn parse<I: IntoIterator<Item = OsString>>(args: I) -> Self {
        let mut parsed = Self::default();
        for arg in args {
            match arg.to_str() {
                Some("--background") => parsed.background = true,
                Some("--no-tray") => parsed.no_tray = true,
                Some("--no-window") => parsed.no_window = true,
                // Unknown flags are ignored so a newer launcher cannot break an
                // older daemon.
                _ => {}
            }
        }
        parsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        Args::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_the_known_flags() {
        assert_eq!(parse(&[]), Args::default());
        let args = parse(&["--background", "--no-tray", "--no-window"]);
        assert!(args.background);
        assert!(args.no_tray);
        assert!(args.no_window);
    }

    #[test]
    fn the_next_version_starts_the_same_way_but_quietly() {
        assert_eq!(parse(&[]).for_next(), ["--background"]);
        let flags = parse(&["--no-tray", "--no-window"]).for_next();
        assert_eq!(
            parse(&flags),
            parse(&["--background", "--no-tray", "--no-window"])
        );
    }

    #[test]
    fn ignores_unknown_flags() {
        assert_eq!(parse(&["--what", "extra"]), Args::default());
        assert!(parse(&["--no-tray", "--something"]).no_tray);
    }
}
