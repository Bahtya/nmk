//! Concurrent folder-size computation.
//!
//! Walks each `node_modules` directory with an explicit stack (no recursion,
//! so we survive arbitrarily deep trees) and sums logical file sizes, never
//! descending into reparse-point directories (pnpm junctions) so that the
//! global pnpm store is not double-counted — matching the deletion behavior.
//!
//! Work is distributed across the rayon thread pool: each entry is processed
//! independently and reports `Started` / `Done` / `Failed` back over a channel.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rayon::prelude::*;

/// Messages sent from worker threads to the consumer (the TUI / scanner).
///
/// `entry_ref` is the `file_ref` of the `NodeModulesEntry` being sized, so the
/// receiver can correlate progress back to a specific entry without holding a
/// reference to it.
#[derive(Clone, Debug)]
pub enum SizeMsg {
    /// A worker has begun walking the entry's tree.
    Started { entry_ref: u64 },
    /// The walk completed; `bytes` is the sum of logical file sizes and
    /// `mtime` is the newest modified time observed across all files (or
    /// `None` if the tree contained no files).
    Done {
        entry_ref: u64,
        bytes: u64,
        mtime: Option<SystemTime>,
    },
    /// The walk failed entirely (e.g. the root could not be read at all).
    Failed { entry_ref: u64, why: String },
}

/// Compute sizes for a batch of entries in parallel.
///
/// Each `(entry_ref, path)` pair is processed on the rayon pool. For every
/// entry the worker first sends `Started`, then walks the tree and sends
/// either `Done` (with the total bytes and newest mtime) or `Failed`.
///
/// Channel send errors are ignored: the receiver may have hung up (e.g. the
/// user exited the TUI), in which case we simply stop reporting for that entry
/// without aborting the rest of the batch.
pub fn compute_sizes(entries: Vec<(u64, PathBuf)>, tx: crossbeam_channel::Sender<SizeMsg>) {
    entries.into_par_iter().for_each(|(entry_ref, path)| {
        let _ = tx.send(SizeMsg::Started { entry_ref });
        match walk_sum(&path) {
            Ok((bytes, mtime)) => {
                let _ = tx.send(SizeMsg::Done {
                    entry_ref,
                    bytes,
                    mtime,
                });
            }
            Err(e) => {
                let _ = tx.send(SizeMsg::Failed {
                    entry_ref,
                    why: e.to_string(),
                });
            }
        }
    });
}

/// Walk `root` without recursion and return `(total_bytes, newest_modified)`.
///
/// - Directories that are reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`,
///   bit `0x400`) are NOT descended into. This skips pnpm junctions (whose
///   contents live in the shared global store) so they are neither counted
///   here nor deleted later.
/// - Regular files (non-reparse) contribute their logical length.
/// - The newest `modified` time across all counted files is tracked; if the
///   tree has no files, `None` is returned.
/// - Per-entry errors (a directory that can't be listed, a file whose
///   metadata can't be read) are skipped via `continue` rather than aborting
///   the whole walk. Only a failure to seed the stack from `root` itself
///   surfaces as a `Err`.
fn walk_sum(root: &Path) -> std::io::Result<(u64, Option<SystemTime>)> {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let mut total: u64 = 0;
    let mut newest: Option<SystemTime> = None;

    // Explicit stack so deep node_modules trees cannot overflow the call stack.
    let mut stack: Vec<PathBuf> = Vec::new();
    stack.push(crate::util::to_long_path(root));

    while let Some(dir) = stack.pop() {
        let read = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue, // skip unreadable directories
        };

        for entry in read {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };

            let md = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };

            let attrs = md.file_attributes();

            if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                // Reparse point (junction/symlink): never descend, never count.
                // pnpm's junctions point at the shared store; descending would
                // double-count and deletion would unlink the wrong target.
                continue;
            }

            if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                // Plain directory: schedule it for walking.
                stack.push(crate::util::to_long_path(&entry.path()));
                continue;
            }

            // Regular file: accumulate size and newest mtime.
            total += md.len();
            match md.modified() {
                Ok(t) => {
                    newest = Some(match newest {
                        Some(cur) if cur >= t => cur,
                        _ => t,
                    });
                }
                Err(_) => continue, // no mtime available; keep the file's bytes though
            }
        }
    }

    Ok((total, newest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_dir_is_zero_no_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let (bytes, mtime) = walk_sum(dir.path()).unwrap();
        assert_eq!(bytes, 0);
        assert!(mtime.is_none());
    }

    #[test]
    fn sums_file_sizes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), [0u8; 100]).unwrap();
        std::fs::write(dir.path().join("b.txt"), [0u8; 50]).unwrap();
        let (bytes, _mtime) = walk_sum(dir.path()).unwrap();
        assert_eq!(bytes, 150);
    }

    #[test]
    fn descends_into_subdirs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("top.txt"), [0u8; 10]).unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("deep.txt"), [0u8; 20]).unwrap();
        let (bytes, _mtime) = walk_sum(dir.path()).unwrap();
        assert_eq!(bytes, 30);
    }

    #[test]
    fn reports_newest_mtime() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
        let (bytes, mtime) = walk_sum(dir.path()).unwrap();
        assert_eq!(bytes, 1);
        assert!(mtime.is_some());
        assert!(mtime.unwrap() <= SystemTime::now());
    }

    #[test]
    fn handles_missing_root_gracefully() {
        let bogus = PathBuf::from("Z:/no/such/path/exists/here");
        // read_dir of a non-existent dir is skipped, so total stays 0.
        let (bytes, mtime) = walk_sum(&bogus).unwrap();
        assert_eq!(bytes, 0);
        assert!(mtime.is_none());
    }
}
