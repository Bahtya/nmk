//! Command-line interface for `nmk`.
//!
//! Defines the [`Cli`] struct parsed by `clap`, including the helper
//! [`Cli::selected_drive_letters`] that normalizes the optional `--drives`
//! argument into uppercase ASCII drive letters.

use std::path::PathBuf;

use clap::Parser;

/// `nmk` — find every `node_modules` folder on disk in seconds and reclaim the space.
#[derive(Parser, Clone, Debug)]
#[command(
    name = "nmk",
    about = "Find every node_modules folder on disk in seconds and delete the ones you no longer need.",
    long_about = None,
)]
pub struct Cli {
    /// Restrict the scan to a subset of fixed NTFS drives, e.g. `C` or `C,D,E`.
    ///
    /// When omitted, all fixed NTFS volumes are scanned.
    #[arg(long, value_name = "LETTERS")]
    pub drives: Option<String>,

    /// Override the working directory used to locate project-local node_modules.
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,

    /// Skip the destructive-action confirmation prompt. Use with care.
    #[arg(long, default_value_t = false)]
    pub no_confirm: bool,

    /// Simulate everything: scan and size as usual, but do not delete anything.
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Force operations past safety guards (e.g. delete protected-by-default paths).
    #[arg(long, default_value_t = false)]
    pub force: bool,

    /// Run without the interactive terminal UI (non-interactive / scripted mode).
    #[arg(long, default_value_t = false)]
    pub no_tui: bool,

    /// Skip the automatic UAC self-elevation (developer / testing affordance).
    ///
    /// When set, nmk runs in place even if not elevated — the MFT scan then fails
    /// with a permission error rather than spawning a UAC prompt. Handy for
    /// driving the TUI inside a terminal multiplexer (e.g. zellij) for E2E tests.
    #[arg(long, default_value_t = false)]
    pub no_elevate: bool,
}

impl Cli {
    /// Parse the command-line arguments into a [`Cli`].
    ///
    /// Thin wrapper around `clap`'s generated `Parser::parse` so the rest of the
    /// crate can call `Cli::parse_args()` without depending on the trait import.
    pub fn parse_args() -> Self {
        <Self as Parser>::parse()
    }

    /// Normalize the optional `--drives` argument into uppercase ASCII letters.
    ///
    /// Accepts inputs like `"C"` or `"C,D,E"` (whitespace and case are tolerated,
    /// non-ASCII separators such as `;` are not). Returns `None` when `--drives`
    /// was not supplied, signalling "scan all fixed NTFS volumes".
    ///
    /// Letters that are not ASCII alphabetic are silently dropped, so `"C,x"`
    /// yields `Some(['C'])` rather than an error — the downstream volume
    /// enumeration will simply produce no match for the bogus letter.
    pub fn selected_drive_letters(&self) -> Option<Vec<char>> {
        self.drives.as_ref().map(|raw| {
            raw.split(|c: char| !c.is_ascii_alphabetic())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.chars().next())
                .map(|c| c.to_ascii_uppercase())
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_selected_letters_single() {
        let cli = Cli {
            drives: Some("C".to_string()),
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        assert_eq!(cli.selected_drive_letters(), Some(vec!['C']));
    }

    #[test]
    fn parses_selected_letters_multiple_with_spaces_and_case() {
        let cli = Cli {
            drives: Some("c, d ,E".to_string()),
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        assert_eq!(cli.selected_drive_letters(), Some(vec!['C', 'D', 'E']));
    }

    #[test]
    fn drops_non_alpha_segments() {
        let cli = Cli {
            drives: Some("C,1,x".to_string()),
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        assert_eq!(cli.selected_drive_letters(), Some(vec!['C', 'X']));
    }

    #[test]
    fn none_when_drives_absent() {
        let cli = Cli {
            drives: None,
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        assert_eq!(cli.selected_drive_letters(), None);
    }

    #[test]
    fn empty_string_yields_empty_vec() {
        let cli = Cli {
            drives: Some(String::new()),
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        assert_eq!(cli.selected_drive_letters(), Some(Vec::new()));
    }

    #[test]
    fn derives_clone_and_debug() {
        let cli = Cli {
            drives: Some("C".to_string()),
            cwd: None,
            no_confirm: false,
            dry_run: false,
            force: false,
            no_tui: false,
            no_elevate: false,
        };
        let cloned = cli.clone();
        assert_eq!(cli.drives, cloned.drives);
        let _ = format!("{:?}", cli);
    }
}
