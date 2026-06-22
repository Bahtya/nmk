//! Core MFT scan: two-pass enumeration of an NTFS volume to find every
//! `node_modules` directory and resolve each to a full filesystem path.
//!
//! Pass 1 walks every MFT record once, building a parent map of *directories
//! only* (only directories can be parents, which keeps the map dramatically
//! smaller than the full record set) and collecting the file ids of every
//! directory whose name equals `node_modules` (case-insensitive).
//!
//! Pass 2 walks each candidate's parent chain up to the NTFS root
//! (file-reference number 5) to reconstruct its absolute path.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use crossbeam_channel::Sender;
use usn_journal_rs::volume::Volume;

/// NTFS file-reference number of the root directory of a volume.
const NTFS_ROOT_FID: u64 = 5;

/// `FILE_ATTRIBUTE_REPARSE_POINT` (junction / symlink).
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// How often (in records seen) to emit a [`ScanProgress`] update during pass 1.
const PROGRESS_INTERVAL: u64 = 200_000;

/// Maximum chain depth while resolving a path. Acts as a cycle guard so a
/// pathological self-/mutually-referential dir map cannot loop forever.
const MAX_CHAIN_DEPTH: usize = 64;

/// Directory-only parent map: `fid -> (name, parent_fid)`.
type DirMap = HashMap<u64, (OsString, u64)>;

/// Lifecycle state of a [`NodeModulesEntry`]'s on-disk size computation.
#[derive(Clone, Debug, PartialEq)]
pub enum SizeState {
    /// Size not yet computed.
    Pending,
    /// Currently being computed by a worker.
    Computing,
    /// Size successfully computed.
    Done,
    /// Size computation failed.
    Failed,
}

/// A single discovered `node_modules` directory.
#[derive(Clone, Debug)]
pub struct NodeModulesEntry {
    /// Absolute filesystem path, e.g. `C:\proj\app\node_modules`.
    pub full_path: PathBuf,
    /// MFT file-reference number of this directory.
    pub file_ref: u64,
    /// MFT file-reference number of the parent directory.
    pub parent_ref: u64,
    /// Root of the volume this entry lives on, e.g. `C:\`.
    pub volume_root: PathBuf,
    /// True if this directory is a reparse point (junction / symlink).
    pub is_reparse: bool,
    /// Total size in bytes once computed; `None` until then.
    pub size: Option<u64>,
    /// Current state of size computation.
    pub size_state: SizeState,
    /// Last-modified time once known; `None` until then.
    pub last_modified: Option<std::time::SystemTime>,
    /// True if deletion is disallowed by the denylist.
    pub protected: bool,
}

/// Progress update emitted during a scan.
#[derive(Clone, Debug)]
pub struct ScanProgress {
    /// Drive letter of the volume being scanned.
    pub volume: char,
    /// MFT records inspected so far.
    pub records_seen: u64,
    /// Number of `node_modules` candidates found so far.
    pub found: usize,
}

/// Resolve a candidate directory's full path by walking its parent chain up to
/// the NTFS root (fid 5).
///
/// Returns `None` if the chain does not reach the root within
/// [`MAX_CHAIN_DEPTH`] steps, or if a parent is missing from `dirs`.
pub(crate) fn resolve_chain(start: u64, dirs: &DirMap, root: &Path) -> Option<PathBuf> {
    let mut parts: Vec<OsString> = Vec::new();
    let mut cur = start;
    for _ in 0..MAX_CHAIN_DEPTH {
        if is_root_frn(cur) {
            break; // reached the NTFS root directory
        }
        let (name, parent) = dirs.get(&cur)?.clone();
        parts.push(name);
        cur = parent;
    }
    if !is_root_frn(cur) {
        return None; // never reached root (chain too deep, missing parent, or cycle)
    }
    parts.reverse();
    let mut p = root.to_path_buf();
    for n in parts {
        p.push(n);
    }
    Some(p)
}

/// Is `frn` the NTFS root directory?
///
/// A file reference is 64 bits: the **low 48 bits are the MFT entry index**, the
/// high 16 bits are a reuse sequence number. The root directory is MFT entry 5,
/// so its full reference is `(sequence << 48) | 5` — not a bare `5`. Comparing
/// the full reference against `5` (as a naive walker does) never matches, so the
/// chain walk hits the root's self-referential "." entry and loops to the depth
/// cap, resolving nothing. Mask the sequence before comparing.
fn is_root_frn(frn: u64) -> bool {
    (frn & 0x0000_FFFF_FFFF_FFFF) == NTFS_ROOT_FID
}

/// Scan an NTFS volume's MFT and return every `node_modules` directory on it.
///
/// `letter` is the drive letter (case-insensitive; normalized to uppercase).
/// `tx` receives periodic [`ScanProgress`] updates and a final one before
/// return. Per-record MFT iteration errors are counted and skipped — only the
/// failure to *open* the volume is fatal.
pub fn scan_volume(letter: char, tx: Sender<ScanProgress>) -> Result<Vec<NodeModulesEntry>> {
    let c = letter.to_ascii_uppercase();

    let volume = Volume::from_drive_letter(c)
        .with_context(|| format!("opening volume {c}:"))?;
    let mft = volume.mft();

    // ---- Pass 1: build dir-only parent map + collect node_modules candidates.
    let mut dirs: DirMap = HashMap::new();
    let mut candidates: Vec<(u64, u64, bool)> = Vec::new(); // (fid, parent_fid, is_reparse)
    let mut records_seen: u64 = 0;
    let mut errors: u64 = 0;

    for r in mft.iter() {
        records_seen += 1;
        let e = match r {
            Ok(e) => e,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        if e.is_dir() {
            let name = e.file_name.clone();
            dirs.insert(e.fid, (name.clone(), e.parent_fid));
            if name.eq_ignore_ascii_case("node_modules") {
                let is_reparse = (e.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
                candidates.push((e.fid, e.parent_fid, is_reparse));
            }
        }

        if records_seen % PROGRESS_INTERVAL == 0 {
            let _ = tx.send(ScanProgress {
                volume: c,
                records_seen,
                found: candidates.len(),
            });
        }
    }

    // ---- Pass 2: resolve each candidate's full path and build entries.
    let volume_root = PathBuf::from(format!("{c}:\\"));
    let mut entries: Vec<NodeModulesEntry> = Vec::with_capacity(candidates.len());

    for (fid, parent_fid, is_reparse) in candidates {
        let full_path = match resolve_chain(fid, &dirs, &volume_root) {
            Some(p) => p,
            None => continue, // unresolvable chain — skip silently
        };
        entries.push(NodeModulesEntry {
            full_path,
            file_ref: fid,
            parent_ref: parent_fid,
            volume_root: volume_root.clone(),
            is_reparse,
            size: None,
            size_state: SizeState::Pending,
            last_modified: None,
            protected: false,
        });
    }

    // Final progress flush so callers always see the true totals.
    let _ = tx.send(ScanProgress {
        volume: c,
        records_seen,
        found: entries.len(),
    });

    // `errors` is intentionally not surfaced as fatal; it is captured here so a
    // future caller / debugger can observe it without changing the signature.
    let _ = errors;

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn dir(name: &str, parent: u64) -> (OsString, u64) {
        (OsString::from(name), parent)
    }

    fn build_map(entries: &[(u64, &str, u64)]) -> DirMap {
        entries.iter().map(|(f, n, p)| (*f, dir(n, *p))).collect()
    }

    #[test]
    fn resolve_chain_simple_chain_to_root() {
        // C:\proj\node_modules
        // fid 5  = root (NTFS root directory)
        // fid 10 = proj        (parent: 5)
        // fid 20 = node_modules (parent: 10)
        let dirs = build_map(&[(10, "proj", 5), (20, "node_modules", 10)]);
        let root = PathBuf::from("C:\\");
        let got = resolve_chain(20, &dirs, &root).expect("should resolve");
        assert_eq!(got, PathBuf::from("C:\\proj\\node_modules"));
    }

    #[test]
    fn resolve_chain_handles_sequence_numbers_in_file_refs() {
        // Real NTFS file references carry a 16-bit sequence number in the HIGH
        // bits; only the low 48 bits are the MFT index. The root (index 5) thus
        // appears as e.g. 0x0005_0000_0000_0005, and the MFT also lists it as a
        // self-referential "." entry. The walker must still recognise it as root
        // and stop — otherwise it loops on the "." self-entry to the depth cap.
        let seq = |index: u64| (0x5u64 << 48) | index;
        let dirs = build_map(&[
            (seq(10), "proj", seq(5)),
            (seq(20), "node_modules", seq(10)),
            // The root's own self-referential entry: name ".", parent = itself.
            (seq(5), ".", seq(5)),
        ]);
        let root = PathBuf::from("C:\\");
        let got = resolve_chain(seq(20), &dirs, &root).expect("should resolve past the root self-entry");
        assert_eq!(got, PathBuf::from("C:\\proj\\node_modules"));
    }

    #[test]
    fn resolve_chain_case_preserving_names() {
        // Names are case-preserving; resolution must keep the recorded casing.
        let dirs = build_map(&[(10, "MyProject", 5), (20, "Node_Modules", 10)]);
        let root = PathBuf::from("D:\\");
        let got = resolve_chain(20, &dirs, &root).expect("should resolve");
        assert_eq!(got, PathBuf::from("D:\\MyProject\\Node_Modules"));
    }

    #[test]
    fn resolve_chain_missing_parent_returns_none() {
        // node_modules at fid 20 whose parent (10) is absent from the map.
        let dirs = build_map(&[(20, "node_modules", 10)]);
        let root = PathBuf::from("C:\\");
        assert_eq!(resolve_chain(20, &dirs, &root), None);
    }

    #[test]
    fn resolve_chain_self_cycle_returns_none_and_terminates() {
        // fid 30 points to itself — must hit the depth cap and return None,
        // rather than looping forever.
        let dirs = build_map(&[(30, "loopdir", 30)]);
        let root = PathBuf::from("C:\\");
        let got = resolve_chain(30, &dirs, &root);
        assert_eq!(got, None, "self-cycle must not resolve and must terminate");
    }

    #[test]
    fn resolve_chain_mutual_cycle_returns_none_and_terminates() {
        // fid 40 -> 41 -> 40 (mutual cycle, never reaches root).
        let dirs = build_map(&[(40, "a", 41), (41, "b", 40)]);
        let root = PathBuf::from("C:\\");
        let got = resolve_chain(40, &dirs, &root);
        assert_eq!(got, None, "mutual cycle must not resolve and must terminate");
    }

    #[test]
    fn resolve_chain_start_at_root_returns_volume_root() {
        // Starting at the root fid itself: no components to add.
        let dirs: DirMap = HashMap::new();
        let root = PathBuf::from("C:\\");
        let got = resolve_chain(NTFS_ROOT_FID, &dirs, &root).expect("root resolves to itself");
        assert_eq!(got, PathBuf::from("C:\\"));
    }

    #[test]
    fn resolve_chain_at_depth_cap_boundary() {
        // A chain exactly MAX_CHAIN_DEPTH long that does NOT reach root should
        // return None; a chain that reaches root within the cap should resolve.
        let mut entries: Vec<(u64, &str, u64)> = Vec::new();
        // Build a chain 100 -> 101 -> ... -> 199 (100 dirs). parent of 199 = 200 (missing).
        // Starting from 100 we can walk 64 hops before the cap, never reaching root.
        for i in 0..100u64 {
            entries.push((100 + i, "d", 101 + i));
        }
        let dirs = build_map(&entries);
        let root = PathBuf::from("C:\\");
        // The 65th hop's parent (200) doesn't exist; we exhaust the depth cap first.
        assert_eq!(resolve_chain(100, &dirs, &root), None);

        // Conversely, a chain within the depth cap that DOES reach root resolves.
        // Topology: 1000 (start, deepest) -> 1001 -> ... -> 1061 -> 1062 -> root(5).
        // fids 1000..1061 (62 nodes) are "d"; fid 1062 is "top" (nearest the root).
        let mut entries2: Vec<(u64, &str, u64)> = Vec::new();
        for i in 0..62u64 {
            entries2.push((1000 + i, "d", 1000 + i + 1));
        }
        entries2.push((1062, "top", NTFS_ROOT_FID));
        let dirs2 = build_map(&entries2);
        let got = resolve_chain(1000, &dirs2, &root).expect("chain to root resolves");
        // From the root the path is: top, then d (1061), d (1060), ..., d (1000).
        let mut expected = PathBuf::from("C:\\");
        expected.push("top");
        for _ in 0..62 {
            expected.push("d");
        }
        assert_eq!(got, expected);
    }
}
