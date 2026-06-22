//! Utility helpers for the `nmk` crate.
//!
//! This module provides small, dependency-light helpers used across the rest
//! of the binary:
//!
//! - long-path (`\\?\`) prefixing for paths exceeding `MAX_PATH`,
//! - human-readable byte formatting (binary units),
//! - the built-in and user-configurable denylists that protect folders from
//!   accidental deletion,
//! - path-protect checks that are case-insensitive and separator-agnostic,
//! - middle-ellipsization that keeps the trailing path component visible.
//!
//! All functions are panic-free in production code paths.

use std::path::{Path, PathBuf};

/// The extended-length path prefix added to bypass the legacy 260-character
/// `MAX_PATH` limit on the Win32 API surface.
const LONG_PATH_PREFIX: &str = r"\\?\";
/// The extended-length prefix used for UNC paths (`\\server\share\...`).
const LONG_UNC_PREFIX: &str = r"\\?\UNC\";

/// Add the `\\?\` extended-length prefix so that paths longer than 260
/// characters work on Windows.
///
/// The function is **idempotent**: a path that already carries the prefix is
/// returned unchanged. Behavior by input class:
///
/// | Input                          | Output                                  |
/// |--------------------------------|-----------------------------------------|
/// | `C:\foo\bar`                   | `\\?\C:\foo\bar`                        |
/// | `\\?\C:\foo\bar`               | unchanged                               |
/// | `\\server\share\foo` (UNC)     | `\\?\UNC\server\share\foo`             |
/// | `\\?\UNC\server\share\foo`     | unchanged                               |
/// | `foo\bar` (relative)           | unchanged (returned as-is)              |
///
/// Comparison is performed on the string form so that unusual `Path` encodings
/// don't trip the idempotency check.
pub fn to_long_path(p: &Path) -> PathBuf {
    // Operate on the string form for a robust prefix comparison.
    let s = match p.to_str() {
        Some(s) => s,
        // If the path can't be represented as UTF-8 (e.g. non-OEM OsString),
        // fall back to returning a clone unmodified — we can't reliably prefix
        // something we can't read.
        None => return p.to_path_buf(),
    };

    // Relative paths cannot carry the prefix meaningfully; leave them alone.
    if !p.is_absolute() {
        return p.to_path_buf();
    }

    // Idempotency: already extended-length (either flavor).
    if s.starts_with(LONG_PATH_PREFIX) || s.starts_with(LONG_UNC_PREFIX) {
        return p.to_path_buf();
    }

    // UNC paths need the dedicated `\\?\UNC\` transformation, with the leading
    // pair of backslashes stripped from the original `\\server\share...`.
    if let Some(rest) = s.strip_prefix(r"\\") {
        // `rest` is `server\share\...`
        let prefixed = format!("{LONG_UNC_PREFIX}{rest}");
        return PathBuf::from(prefixed);
    }

    // Regular absolute path: prepend `\\?\`.
    let prefixed = format!("{LONG_PATH_PREFIX}{s}");
    PathBuf::from(prefixed)
}

/// Format a byte count into a human-readable string using binary units
/// (B, KiB, MiB, GiB, TiB) with two decimal places.
///
/// Examples: `0 B`, `512 B`, `1.00 KiB`, `1.23 GiB`. Values that would exceed
/// TiB continue to render in TiB (e.g. 2^50 bytes -> `1024.00 TiB`).
///
/// Implemented by hand — no external formatting crate required.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    const BASE: f64 = 1024.0;

    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit_idx = 0usize;
    while value >= BASE && unit_idx < UNITS.len() - 1 {
        value /= BASE;
        unit_idx += 1;
    }

    format!("{:.2} {}", value, UNITS[unit_idx])
}

/// Return the hardcoded denylist of protected roots.
///
/// Contains:
/// - `C:\Windows`
/// - `C:\Program Files`
/// - `C:\Program Files (x86)`
/// - `%APPDATA%\npm`
/// - `%LOCALAPPDATA%\pnpm`
/// - `%LOCALAPPDATA%\yarn`
///
/// Environment variables are expanded at call time. Any entry whose expansion
/// fails (variable unset, non-Unicode, etc.) is silently skipped rather than
/// propagating an error.
pub fn default_denylist() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();

    // Fixed system roots — always present on a healthy Windows install.
    out.push(PathBuf::from(r"C:\Windows"));
    out.push(PathBuf::from(r"C:\Program Files"));
    out.push(PathBuf::from(r"C:\Program Files (x86)"));

    // Env-var-driven package-manager caches.
    if let Some(p) = expand_env(r"%APPDATA%\npm") {
        out.push(p);
    }
    if let Some(p) = expand_env(r"%LOCALAPPDATA%\pnpm") {
        out.push(p);
    }
    if let Some(p) = expand_env(r"%LOCALAPPDATA%\yarn") {
        out.push(p);
    }

    out
}

/// Expand a `%VAR%`-style path against the process environment.
///
/// Returns `None` if any referenced variable is unset or the result is not
/// valid Unicode. Only handles the simple `%NAME%` form used by the denylist
/// (no nested expansion, no `%%` escapes).
fn expand_env(s: &str) -> Option<PathBuf> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        match rest.find('%') {
            None => {
                out.push_str(rest);
                break;
            }
            Some(open) => {
                out.push_str(&rest[..open]);
                let after_open = &rest[open + 1..];
                match after_open.find('%') {
                    None => {
                        // Unterminated `%` — treat literally and stop.
                        out.push('%');
                        out.push_str(after_open);
                        break;
                    }
                    Some(close) => {
                        let name = &after_open[..close];
                        let value = std::env::var(name).ok()?;
                        out.push_str(&value);
                        rest = &after_open[close + 1..];
                    }
                }
            }
        }
    }
    if out.is_empty() {
        return None;
    }
    Some(PathBuf::from(out))
}

/// Load the user's custom denylist from `%APPDATA%\nmk\denylist.txt`.
///
/// Format:
/// - one path per line,
/// - `#` begins a comment (anywhere on the line — the rest is ignored),
/// - lines are trimmed; blank lines are skipped.
///
/// A missing file yields an empty `Vec` (no error). Other I/O errors are
/// also swallowed into an empty `Vec` to keep the TUI resilient — a missing
/// or unreadable denylist should never block a scan.
pub fn load_user_denylist() -> Vec<PathBuf> {
    let appdata = match std::env::var("APPDATA") {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };

    let path = Path::new(&appdata).join("nmk").join("denylist.txt");
    let contents = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    for raw in contents.lines() {
        // Strip an inline-or-full-line comment.
        let stripped = match raw.find('#') {
            Some(idx) => &raw[..idx],
            None => raw,
        };
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(PathBuf::from(trimmed));
    }
    out
}

/// Return `true` if `path` equals or is nested underneath any denylist entry.
///
/// Windows paths are case-insensitive *and* accept both `\` and `/` as
/// separators, so comparison normalizes both sides by lowercasing and by
/// treating `/` as `\`.
///
/// A path matches an entry if (after normalization) it is either equal to the
/// entry or starts with the entry followed by a separator. The latter guards
/// against false positives like `C:\WindowsFoo` matching `C:\Windows`.
pub fn is_protected(path: &Path, denylist: &[PathBuf]) -> bool {
    let norm_path = match path.to_str() {
        Some(s) => normalize(s),
        None => return false, // can't compare non-Unicode safely
    };

    for entry in denylist {
        let norm_entry = match entry.to_str() {
            Some(s) => normalize(s),
            None => continue,
        };
        if norm_entry.is_empty() {
            continue;
        }
        if norm_path == norm_entry {
            return true;
        }
        // `norm_path` must start with `norm_entry\` to be nested under it.
        let prefix_with_sep: String =
            std::iter::once(norm_entry.as_str()).chain(std::iter::once("\\")).collect();
        if norm_path.starts_with(&prefix_with_sep) {
            return true;
        }
    }
    false
}

/// Lowercase a path string and convert all forward slashes to backslashes so
/// that two Windows paths that differ only in casing or separator style
/// compare equal.
fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| if c == '/' { '\\' } else { c.to_ascii_lowercase() })
        .collect()
}

/// Truncate `s` to roughly `max_len` characters using a middle ellipsis,
/// preserving the **first** portion (~40% of the budget) and the **final**
/// path component (so `node_modules` and its immediate parent stay visible).
///
/// Behavior:
/// - If `s.len() <= max_len`, return `s` unchanged.
/// - If `max_len` is too small to fit any head + `…` + tail (i.e. <= the
///   length of the final component + 1), fall back to keeping just the tail,
///   truncated from the left to fit `max_len`.
/// - The ellipsis character `…` counts as one character toward the budget.
///
/// Examples:
/// - `truncate_path_middle("a/b/c", 50)` -> `"a/b/c"` (passthrough).
/// - `truncate_path_middle(r"C:\very\long\...\project\node_modules", 30)`
///   keeps the leading part of the drive prefix and the trailing
///   `node_modules`, joining them with `…`.
pub fn truncate_path_middle(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    // We need at least room for one char + ellipsis + one char to be useful.
    if max_len < 3 {
        // Degenerate budget: keep the very tail of the string.
        return tail_left(&s.chars().collect::<Vec<_>>().iter().collect::<String>(), max_len);
    }

    // Identify the final path component (after the last separator).
    let last_sep = s.rfind(|c| c == '\\' || c == '/').map(|i| i + 1).unwrap_or(0);
    let tail = &s[last_sep..];

    // Budget after reserving room for ellipsis + tail.
    let ellipsis_len = 1usize; // '…' is a single char in Rust's char model
    let tail_budget_needed = tail.chars().count();
    let head_budget = if max_len > ellipsis_len + tail_budget_needed {
        max_len - ellipsis_len - tail_budget_needed
    } else {
        // Tail alone won't fit comfortably; fall back to left-truncating the
        // whole string to show as much of the tail as possible.
        let chars: Vec<char> = s.chars().collect();
        let take: Vec<char> = chars[chars.len().saturating_sub(max_len)..].iter().copied().collect();
        return take.into_iter().collect();
    };

    // Carve the head from the beginning of `s`, taking `head_budget` chars
    // (char-boundary safe because we count chars, not bytes).
    let head_chars: Vec<char> = s.chars().take(head_budget).collect();
    let head: String = head_chars.into_iter().collect();

    format!("{head}…{tail}")
}

/// Left-truncate a string to `max_len` characters by dropping characters from
/// the front (so the visible suffix is preserved). Used as a fallback when
/// even the tail + ellipsis doesn't fit the budget.
fn tail_left(s: &str, max_len: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_len {
        return s.to_string();
    }
    let start = chars.len() - max_len;
    chars[start..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ----------------------------- to_long_path -----------------------------

    #[test]
    fn to_long_path_plain_absolute() {
        let p = Path::new(r"C:\Users\foo\bar");
        let got = to_long_path(p);
        assert_eq!(got, PathBuf::from(r"\\?\C:\Users\foo\bar"));
    }

    #[test]
    fn to_long_path_already_prefixed_is_idempotent() {
        let p = PathBuf::from(r"\\?\C:\Users\foo\bar");
        let got = to_long_path(&p);
        assert_eq!(got, p);
    }

    #[test]
    fn to_long_path_unc() {
        let p = Path::new(r"\\server\share\foo");
        let got = to_long_path(p);
        assert_eq!(got, PathBuf::from(r"\\?\UNC\server\share\foo"));
    }

    #[test]
    fn to_long_path_unc_already_prefixed_is_idempotent() {
        let p = PathBuf::from(r"\\?\UNC\server\share\foo");
        let got = to_long_path(&p);
        assert_eq!(got, p);
    }

    #[test]
    fn to_long_path_relative_unchanged() {
        let p = Path::new(r"foo\bar");
        let got = to_long_path(p);
        assert_eq!(got, PathBuf::from(r"foo\bar"));
    }

    // ----------------------------- format_bytes -----------------------------

    #[test]
    fn format_bytes_zero() {
        assert_eq!(format_bytes(0), "0 B");
    }

    #[test]
    fn format_bytes_below_kib() {
        assert_eq!(format_bytes(1023), "1023 B");
    }

    #[test]
    fn format_bytes_exactly_one_kib() {
        assert_eq!(format_bytes(1024), "1.00 KiB");
    }

    #[test]
    fn format_bytes_mib_range() {
        assert_eq!(format_bytes(1_500_000), "1.43 MiB");
    }

    #[test]
    fn format_bytes_tib_range() {
        let one_tib: u64 = 1 << 40;
        assert_eq!(format_bytes(one_tib), "1.00 TiB");
    }

    // ----------------------------- is_protected -----------------------------

    #[test]
    fn is_protected_exact_match() {
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(is_protected(&Path::new(r"C:\Windows"), &dl));
    }

    #[test]
    fn is_protected_nested() {
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(is_protected(&Path::new(r"C:\Windows\System32\drivers"), &dl));
    }

    #[test]
    fn is_protected_case_insensitive() {
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(is_protected(&Path::new(r"c:\windows"), &dl));
        assert!(is_protected(&Path::new(r"C:\WINDOWS\System32"), &dl));
    }

    #[test]
    fn is_protected_separator_variant() {
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(is_protected(&Path::new(r"C:/Windows/System32"), &dl));
    }

    #[test]
    fn is_protected_prefix_not_directory() {
        // `C:\WindowsFoo` must NOT be treated as nested under `C:\Windows`.
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(!is_protected(&Path::new(r"C:\WindowsFoo"), &dl));
    }

    #[test]
    fn is_protected_non_match() {
        let dl = vec![PathBuf::from(r"C:\Windows")];
        assert!(!is_protected(&Path::new(r"C:\Users\me\project"), &dl));
    }

    #[test]
    fn is_protected_empty_denylist() {
        assert!(!is_protected(&Path::new(r"C:\anything"), &[]));
    }

    // -------------------------- truncate_path_middle ------------------------

    #[test]
    fn truncate_short_passthrough() {
        assert_eq!(truncate_path_middle("abc", 50), "abc");
    }

    #[test]
    fn truncate_long_keeps_tail() {
        let s = r"C:\some\very\long\path\that\goes\on\and\on\project\node_modules";
        let got = truncate_path_middle(s, 30);
        // truncate_path_middle is char-oriented: the result fits in `max_len`
        // *characters* (the ellipsis `…` is 1 char but 3 bytes, so check chars).
        assert!(got.chars().count() <= 30, "got = {got:?} ({} chars)", got.chars().count());
        assert!(got.ends_with("node_modules"), "tail lost: {got:?}");
        assert!(got.contains('…'), "missing ellipsis: {got:?}");
    }

    #[test]
    fn truncate_keeps_head_and_tail() {
        let s = r"C:\a\b\c\d\e\f\g\h\node_modules";
        let got = truncate_path_middle(s, 15);
        // Head should start with the drive letter; tail should be node_modules.
        assert!(got.starts_with('C'), "head lost: {got:?}");
        assert!(got.ends_with("node_modules"), "tail lost: {got:?}");
        assert!(got.contains('…'), "missing ellipsis: {got:?}");
    }

    #[test]
    fn truncate_tiny_budget_keeps_tail_only() {
        let s = "abcdefghij";
        // Budget smaller than head+ellipsis+tail — should still return
        // something no longer than max_len.
        let got = truncate_path_middle(s, 4);
        assert!(got.chars().count() <= 4, "got = {got:?}");
        assert!(s.ends_with(&got), "tail not preserved: {got:?}");
    }

    #[test]
    fn truncate_multibyte_safe() {
        // Contains multi-byte chars to ensure we never split mid-codepoint.
        // The 12-char tail "node_modules" needs a budget >= 12 to be preserved.
        let s = "αβγδ/node_modules";
        let got = truncate_path_middle(s, 16); // head_budget = 16 - 1(…) - 12 = 3 chars
        assert!(got.chars().count() <= 16, "got = {got:?}");
        assert!(got.ends_with("node_modules"), "tail lost: {got:?}");
        // Head must be a whole number of chars (no broken UTF-8 from slicing).
        assert!(got.contains('…'));
    }
}
