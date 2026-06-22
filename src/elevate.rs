//! Windows-only UAC elevation helpers.
//!
//! `is_elevated()` checks whether the current process already runs with
//! administrator privileges; `relaunch_self()` re-launches the current
//! executable via the `runas` verb to trigger a UAC prompt and exits the
//! current process (it never returns).

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Returns `true` if the current process has an elevated (administrator) token.
///
/// Any failure while querying the token is treated as "not elevated" rather
/// than panicking — callers can simply retry via [`relaunch_self`].
pub fn is_elevated() -> bool {
    is_elevated_inner().unwrap_or(false)
}

fn is_elevated_inner() -> Result<bool, ()> {
    unsafe {
        let mut token: HANDLE = HANDLE(std::ptr::null_mut());
        // TOKEN_QUERY is a TOKEN_ACCESS_MASK; the API expects it directly.
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|_| ())?;

        let mut elevation = TOKEN_ELEVATION {
            TokenIsElevated: 0,
        };
        let mut ret_len: u32 = 0;
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .map_err(|_| ())?;

        Ok(elevation.TokenIsElevated != 0)
    }
}

/// Relaunch the current executable **elevated**, hosted in a PowerShell window,
/// via the `runas` verb (UAC prompt).
///
/// Rather than re-launching `nmk.exe` directly — which Windows hosts in a bare
/// `cmd`-style console — we launch `powershell.exe -NoExit -NoProfile -Command
/// "& '<nmk.exe>' <args>"`. After approving UAC the interactive window is
/// PowerShell (not cmd), and `-NoExit` keeps it open so any panic/error output
/// stays visible and the user lands at a PS prompt when the TUI quits.
///
/// `extra_args` are the CLI tokens to forward to the elevated nmk (e.g.
/// `--cwd <dir>`, `--drives C`). Every token (and the exe path) is single-quoted
/// for PowerShell — single-quoted PS strings are fully literal, so Windows paths
/// pass through untouched regardless of spaces or backslashes. The cwd captured
/// *before* the relaunch is passed as the launch directory (UAC resets the
/// elevated process's cwd to system32).
///
/// After the call this function terminates the process:
/// - exit code `0` if the elevation succeeded,
/// - exit code `1` (with a message on stderr) if the user declined UAC or the
///   launch otherwise failed (`HINSTANCE` <= 32).
///
/// It therefore has return type `!`.
pub fn relaunch_self(extra_args: &[String]) -> ! {
    let exe = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();

    // PowerShell command body: & '<exe>' '<arg>' '<arg>' ...
    let mut cmd = match &exe {
        Some(p) => format!("& {}", ps_quote(&p.to_string_lossy())),
        None => String::new(),
    };
    for a in extra_args {
        if a.is_empty() {
            continue;
        }
        cmd.push(' ');
        cmd.push_str(&ps_quote(a));
    }

    let params = format!("-NoExit -NoProfile -Command \"{cmd}\"");
    let params_h = HSTRING::from(&params[..]);
    let ps_h = HSTRING::from("powershell.exe");
    let cwd_h = cwd.as_ref().map(|p| HSTRING::from(p.as_path()));
    let verb = HSTRING::from("runas");

    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(ps_h.as_ptr()),
            PCWSTR(params_h.as_ptr()),
            match cwd_h.as_ref() {
                Some(h) => PCWSTR(h.as_ptr()),
                None => PCWSTR::null(),
            },
            SW_SHOWNORMAL,
        )
    };

    if (result.0 as isize) <= 32 {
        eprintln!(
            "Failed to relaunch nmk as administrator via PowerShell (ShellExecuteW returned {}). \
             Did you decline the UAC prompt?",
            result.0 as isize
        );
        std::process::exit(1);
    }

    std::process::exit(0);
}

/// Wrap a single token as a PowerShell single-quoted string.
///
/// Single-quoted PS strings are fully literal (no interpolation, no escaping of
/// `\`, `$`, etc.), so this is safe for flags (`--cwd`), letters (`C`), and
/// Windows paths alike. Embedded single quotes are doubled (`'` -> `''`), per
/// PowerShell's only escaping rule inside single quotes.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::ps_quote;

    #[test]
    fn ps_quote_simple_flag() {
        // Flags pass through as literal single-quoted PS strings.
        assert_eq!(ps_quote("--cwd"), "'--cwd'");
    }

    #[test]
    fn ps_quote_windows_path_with_backslashes() {
        // Backslashes must survive verbatim (no escaping inside PS single quotes).
        assert_eq!(ps_quote(r"C:\Users\liuwe\nmk"), r"'C:\Users\liuwe\nmk'");
    }

    #[test]
    fn ps_quote_path_with_spaces() {
        // Spaces are fine — the whole token is one single-quoted string.
        assert_eq!(ps_quote(r"C:\Program Files\X"), r"'C:\Program Files\X'");
    }

    #[test]
    fn ps_quote_doubles_embedded_single_quotes() {
        // The only escape rule inside PS single quotes: ' -> ''.
        assert_eq!(ps_quote("it's"), "'it''s'");
    }
}
