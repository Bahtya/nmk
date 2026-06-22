//! Fixed-drive enumeration via the Win32 API.
//!
//! Walks `GetLogicalDriveStringsW`, keeps only fixed (local) NTFS volumes, and
//! collects label / fs / capacity metadata for each. Non-fixed, non-NTFS, or
//! unreadable drives are silently skipped — the returned vector only contains
//! the drives we can actually hand off to the MFT scanner.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use anyhow::Result;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
};

/// A single fixed NTFS volume discovered on the machine.
#[derive(Clone, Debug)]
pub struct Drive {
    /// Uppercase drive letter, e.g. `'C'`.
    pub letter: char,
    /// Volume root path, e.g. `C:\`.
    pub root: PathBuf,
    /// Filesystem volume label (may be empty).
    pub label: String,
    /// Filesystem name, e.g. `"NTFS"`.
    pub fs: String,
    /// Total capacity of the volume in bytes.
    pub total_bytes: u64,
    /// Total free space on the volume in bytes.
    pub free_bytes: u64,
}

/// Decode a UTF-16 buffer up to the first NUL into a Rust `String`.
///
/// Trailing NULs and any garbage past the terminator are dropped. Lossy decoding
/// is used so a single malformed character never causes a drive to be skipped.
fn utf16_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Enumerate every fixed NTFS drive on the system.
///
/// Drives that are not fixed, not NTFS, or whose metadata cannot be read are
/// skipped rather than producing an error. Returns an empty vector if no usable
/// drives were found.
pub fn enumerate_fixed_ntfs() -> Result<Vec<Drive>> {
    let mut drives: Vec<Drive> = Vec::new();

    // 1. Collect the null-terminated list of "X:\" root paths.
    let mut buf = vec![0u16; 512];
    // GetLogicalDriveStringsW returns the char count written (excl. final null),
    // or the required buffer size if it doesn't fit — it does NOT return a Result.
    let written = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) };

    // `written` is the char count excluding the final terminating null. If the
    // buffer was too small, bail loudly rather than handing back a truncated set.
    if written as usize >= buf.len() {
        anyhow::bail!(
            "GetLogicalDriveStringsW returned {} chars which does not fit in our {}-char buffer",
            written,
            buf.len()
        );
    }
    buf.truncate(written as usize);

    // Split on the embedded NULs. Each non-empty slice is a "X:\" string.
    for root_chunk in buf.split(|&c| c == 0) {
        if root_chunk.is_empty() {
            continue;
        }
        let root_utf16: Vec<u16> = root_chunk.to_vec();
        let root_hstr = HSTRING::from_wide(&root_utf16);
        let root_pcwstr = PCWSTR(root_hstr.as_ptr());

        // 2. Keep only fixed drives (DRIVE_FIXED == 3). Compare to the literal
        //    so we don't depend on the windows-rs const name.
        let drive_type = unsafe { GetDriveTypeW(root_pcwstr) };
        if drive_type != 3 {
            continue;
        }

        let root_path = PathBuf::from(OsString::from_wide(&root_utf16));

        // 3. Pull volume label + filesystem name; require NTFS.
        let mut name_buf = vec![0u16; 261]; // MAX_PATH + 1
        let mut fs_buf = vec![0u16; 16];

        let fs_ok = unsafe {
            GetVolumeInformationW(
                root_pcwstr,
                Some(&mut name_buf[..]),
                None,
                None,
                None,
                Some(&mut fs_buf[..]),
            )
            .is_ok()
        };
        if !fs_ok {
            // Can't read filesystem info — likely no media / permission issue.
            continue;
        }

        let label = utf16_to_string(&name_buf);
        let fs = utf16_to_string(&fs_buf);
        if !fs.eq_ignore_ascii_case("NTFS") {
            continue;
        }

        // 4. Capacity. free_bytes is total free (not per-user free_caller).
        let mut free_caller: u64 = 0;
        let mut total: u64 = 0;
        let mut total_free: u64 = 0;
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                root_pcwstr,
                Some(&mut free_caller as *mut u64),
                Some(&mut total as *mut u64),
                Some(&mut total_free as *mut u64),
            )
            .is_ok()
        };
        if !space_ok {
            continue;
        }

        // 5. Build the Drive. letter = first char uppercased; missing first char
        //    would be absurd for a valid "X:\" string, but guard defensively.
        let letter = root_utf16
            .first()
            .copied()
            .map(|c| (c as u8 as char).to_ascii_uppercase())
            .unwrap_or('?');

        drives.push(Drive {
            letter,
            root: root_path,
            label,
            fs,
            total_bytes: total,
            free_bytes: total_free,
        });
    }

    Ok(drives)
}
