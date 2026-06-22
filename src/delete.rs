//! Recursive HARD delete of `node_modules` trees with strong safety.
//!
//! Behaviour highlights:
//! * Explicit depth-first stack (post-order) so deep trees don't blow the call stack.
//! * `crate::util::to_long_path` is applied to every path handed to the fs APIs so
//!   `>260`-char Windows paths work.
//! * Reparse points (junctions / symlinks) are detected and only the *link itself*
//!   is removed — never descended into (protects the pnpm global store).
//! * Read-only files/dirs have their read-only bit cleared before removal.
//! * Per-item failures are recorded in `summary.failed` and the walk continues.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crossbeam_channel::Sender;

use crate::util::to_long_path;

/// Aggregated outcome of deleting one `node_modules` root.
#[derive(Clone, Debug, Default)]
pub struct DeleteSummary {
    pub root: PathBuf,
    pub deleted_bytes: u64,
    pub deleted_files: u64,
    pub deleted_dirs: u64,
    pub failed: Vec<(PathBuf, String)>,
    pub was_reparse: bool,
}

/// Live progress event emitted during a delete.
#[derive(Clone, Debug)]
pub struct DeleteProgress {
    pub root: PathBuf,
    pub deleted: u64,
    pub failed: u64,
}

/// Windows file-attribute bit for "reparse point" (junction / symlink).
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// Windows file-attribute bit for "read-only".
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
/// Windows file-attribute bit for "directory".
///
/// We test this raw bit rather than `Metadata::is_dir()` because Rust's
/// `is_dir()` returns `false` for reparse points — so a directory junction
/// (which has both DIRECTORY and REPARSE_POINT set) would otherwise be mistaken
/// for a file, sent to `remove_file`, fail with access-denied, and block
/// deletion of the whole `node_modules` tree.
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// Recursively hard-deletes the tree rooted at `root`.
///
/// `root` is resolved through `to_long_path` before any filesystem call. If `root`
/// is itself a reparse point, only the link is removed and `was_reparse` is set;
/// otherwise the contents are walked and removed, then the now-empty root dir is
/// deleted.
pub fn delete_tree(root: &Path, tx: Option<Sender<DeleteProgress>>) -> DeleteSummary {
    let long_root = to_long_path(root);
    let mut summary = DeleteSummary {
        // Store the logical (un-prefixed) path the caller asked to delete, so
        // summaries line up with `NodeModulesEntry::full_path` for pruning and
        // display cleanly. The `\\?\`-prefixed `long_root` is used only for the
        // actual filesystem calls below.
        root: root.to_path_buf(),
        ..Default::default()
    };

    // Decide on the root via symlink_metadata (do NOT follow).
    let root_meta = match std::fs::symlink_metadata(&long_root) {
        Ok(m) => m,
        Err(e) => {
            summary
                .failed
                .push((long_root.clone(), format!("root metadata: {e}")));
            report(&tx, &summary);
            return summary;
        }
    };

    // Root itself is a reparse point: remove the link only, never descend.
    if root_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        summary.was_reparse = true;
        remove_one_dir(&long_root, &root_meta, &mut summary);
        report(&tx, &summary);
        return summary;
    }

    // Stack-based post-order traversal. Entries are `(path, visited)`.
    //  - popped with visited=false: re-push (path, true), then push child dirs.
    //    Files in this directory are removed immediately on first sight.
    //  - popped with visited=true:  directory is now empty -> remove it.
    let mut stack: Vec<(PathBuf, bool)> = vec![(long_root.clone(), false)];
    let mut processed: u64 = 0;

    while let Some((dir, visited)) = stack.pop() {
        if !visited {
            // First sight of `dir`. List and handle its entries.
            let read = match std::fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    summary
                        .failed
                        .push((dir.clone(), format!("read_dir: {e}")));
                    processed += 1;
                    if processed % 256 == 0 {
                        report(&tx, &summary);
                    }
                    continue;
                }
            };

            // Re-push this dir so we come back and remove it after its children.
            stack.push((dir.clone(), true));

            for entry in read {
                let entry = match entry {
                    Ok(en) => en,
                    Err(e) => {
                        summary
                            .failed
                            .push((dir.clone(), format!("dir entry: {e}")));
                        continue;
                    }
                };
                let raw_path = entry.path();
                let child = to_long_path(&raw_path);

                let child_meta = match std::fs::symlink_metadata(&child) {
                    Ok(m) => m,
                    Err(e) => {
                        summary
                            .failed
                            .push((child.clone(), format!("metadata: {e}")));
                        continue;
                    }
                };

                let attrs = child_meta.file_attributes();
                let is_reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
                // Raw bit, NOT is_dir(): junctions (dir + reparse) must still
                // count as directories so they hit the link-removal path.
                let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;

                if is_dir {
                    if is_reparse {
                        // A directory that is a reparse point: remove the LINK ONLY.
                        remove_one_dir(&child, &child_meta, &mut summary);
                    } else {
                        // Schedule directory for post-order removal.
                        stack.push((child, false));
                    }
                } else {
                    // A file (possibly a reparse-point file / symlink): remove it.
                    remove_one_file(&child, &child_meta, &mut summary);
                }

                processed += 1;
                if processed % 256 == 0 {
                    report(&tx, &summary);
                }
            }

            processed += 1;
            if processed % 256 == 0 {
                report(&tx, &summary);
            }
        } else {
            // `visited=true`: this directory's children have been processed.
            // Re-stat in case attrs changed, then remove it.
            let meta = match std::fs::symlink_metadata(&dir) {
                Ok(m) => m,
                Err(e) => {
                    summary
                        .failed
                        .push((dir.clone(), format!("metadata: {e}")));
                    continue;
                }
            };
            remove_one_dir(&dir, &meta, &mut summary);

            processed += 1;
            if processed % 256 == 0 {
                report(&tx, &summary);
            }
        }
    }

    report(&tx, &summary);
    summary
}

/// Remove a single file, clearing the read-only bit first if necessary.
fn remove_one_file(path: &Path, meta: &std::fs::Metadata, summary: &mut DeleteSummary) {
    if meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
        // Best effort: clear read-only. Ignore failure here; the remove attempt
        // below is the source of truth for the recorded error.
        let _ = clear_readonly(path);
    }
    match std::fs::remove_file(path) {
        Ok(()) => {
            summary.deleted_files += 1;
            summary.deleted_bytes += meta.len();
        }
        Err(e) => {
            summary
                .failed
                .push((path.to_path_buf(), format!("remove_file: {e}")));
        }
    }
}

/// Remove a single *empty* directory (or a reparse-point link), clearing the
/// read-only bit first if necessary.
fn remove_one_dir(path: &Path, meta: &std::fs::Metadata, summary: &mut DeleteSummary) {
    if meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
        let _ = clear_readonly(path);
    }
    // `remove_dir` removes the directory itself; for a reparse point it removes
    // the *link* and does not follow the target.
    match std::fs::remove_dir(path) {
        Ok(()) => {
            summary.deleted_dirs += 1;
        }
        Err(e) => {
            summary
                .failed
                .push((path.to_path_buf(), format!("remove_dir: {e}")));
        }
    }
}

/// Clear the read-only attribute on `path` via `set_permissions(readonly=false)`.
fn clear_readonly(path: &Path) -> std::io::Result<()> {
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_readonly(false);
    std::fs::set_permissions(path, perms)
}

/// Emit a progress snapshot if a channel is attached.
fn report(tx: &Option<Sender<DeleteProgress>>, summary: &DeleteSummary) {
    if let Some(tx) = tx {
        let _ = tx.try_send(DeleteProgress {
            root: summary.root.clone(),
            deleted: summary.deleted_files + summary.deleted_dirs,
            failed: summary.failed.len() as u64,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// Create a fresh, uniquely-named directory under the system temp dir.
    fn unique_tmp(name: &str) -> PathBuf {
        let base = std::env::temp_dir();
        let mut p = base.join(format!(
            "nmk_delete_{}_{}_{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let mut i = 0;
        while p.exists() {
            i += 1;
            p = p.with_extension(format!("alt{i}"));
        }
        fs::create_dir_all(&p).expect("create tmp dir");
        p
    }

    #[test]
    fn deletes_nested_files_and_dirs_and_removes_root() {
        let root = unique_tmp("nested");
        // Layout:
        // root/a.txt
        // root/sub/ -> b.txt, deep/ -> c.txt
        fs::write(root.join("a.txt"), "aaa").unwrap();
        let sub = root.join("sub");
        fs::create_dir_all(sub.join("deep")).unwrap();
        fs::write(sub.join("b.txt"), "bbbb").unwrap();
        fs::write(sub.join("deep").join("c.txt"), "cc").unwrap();

        let summary = delete_tree(&root, None);

        assert!(!root.exists(), "root should be gone");
        assert!(summary.failed.is_empty(), "no failures: {:?}", summary.failed);
        assert_eq!(summary.deleted_files, 3);
        assert_eq!(summary.deleted_dirs, 3); // root, sub, deep
        assert!(!summary.was_reparse);
    }

    #[test]
    fn deletes_readonly_file() {
        let root = unique_tmp("rofile");
        let f = root.join("locked.txt");
        fs::write(&f, "data").unwrap();
        let mut perms = fs::metadata(&f).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&f, perms).unwrap();

        let summary = delete_tree(&root, None);

        assert!(!f.exists(), "read-only file should be deleted");
        assert!(!root.exists(), "root should be gone");
        assert!(summary.failed.is_empty(), "no failures: {:?}", summary.failed);
        assert_eq!(summary.deleted_files, 1);
    }

    #[test]
    fn deletes_nested_readonly_dir() {
        let root = unique_tmp("rodir");
        let inner = root.join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("x.txt"), "x").unwrap();
        // Make the inner directory itself read-only (file_attributes & 0x1).
        let mut perms = fs::metadata(&inner).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&inner, perms).unwrap();

        let summary = delete_tree(&root, None);

        assert!(!inner.exists(), "read-only inner dir should be deleted");
        assert!(!root.exists(), "root should be gone");
        assert!(summary.failed.is_empty(), "no failures: {:?}", summary.failed);
        assert_eq!(summary.deleted_dirs, 2); // root, inner
    }

    /// The critical safety property: a junction (pnpm-style) *inside* a
    /// node_modules tree must be unlinked, never followed — the linked target's
    /// files must survive the delete. `mklink /J` creates a real directory
    /// junction without needing administrator privileges.
    #[test]
    fn junction_inside_tree_target_survives() {
        let tmp = unique_tmp("junction");
        // The protected target — analogous to the global pnpm store.
        let store_pkg = tmp.join("store").join("pkg");
        fs::create_dir_all(&store_pkg).unwrap();
        fs::write(store_pkg.join("secret.txt"), "must-survive").unwrap();

        // The node_modules tree we delete: a real dir holding a real file and a
        // junction whose target is the protected store.
        let nm = tmp.join("proj").join("node_modules");
        fs::create_dir_all(&nm).unwrap();
        fs::write(nm.join("keep.txt"), "bye").unwrap();

        let link = nm.join(".pnpm");
        let mklink = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &store_pkg.to_string_lossy(),
            ])
            .output()
            .expect("failed to spawn cmd for mklink");
        assert!(
            mklink.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&mklink.stderr)
        );
        // Sanity: the link is genuinely a reparse point.
        let link_attrs = fs::symlink_metadata(&link).unwrap().file_attributes();
        assert_ne!(link_attrs & 0x400, 0, "link should be a reparse point");

        let summary = delete_tree(&nm, None);

        assert!(!nm.exists(), "node_modules should be gone");
        assert!(summary.failed.is_empty(), "no failures: {:?}", summary.failed);
        assert!(!summary.was_reparse, "root was a real dir, not a link");
        // The whole point: the junction target's contents are untouched.
        assert!(
            store_pkg.join("secret.txt").exists(),
            "JUNCTION WAS FOLLOWED — target file was deleted!"
        );
    }
}
