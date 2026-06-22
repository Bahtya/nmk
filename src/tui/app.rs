//! Application state machine.
//!
//! [`App`] holds the entire TUI state. The event loop in [`super::run`] feeds it
//! [`AppMessage`]s via [`App::handle`], which mutates state and may transition
//! between [`Screen`]s. Worker threads are spawned here (volumes on start, scan
//! when the picker is confirmed or `--drives` is given, size after scan, delete
//! after the confirm modal) and post their results back onto the channel.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::SystemTime;

use crossbeam_channel::Sender;

use crate::cli::Cli;
use crate::delete::{self, DeleteSummary};
use crate::mft::{self, NodeModulesEntry, ScanProgress, SizeState};
use crate::size::{self, SizeMsg};
use crate::util;
use crate::volumes::{self, Drive};

use ratatui::Frame;

/// Top-level screen the UI is currently rendering.
#[derive(Clone, Debug)]
pub enum Screen {
    /// Drive-selection picker.
    Picker,
    /// MFT scan in progress.
    Scanning,
    /// Browsing discovered `node_modules` entries.
    Results,
    /// Confirmation modal before destructive delete.
    ConfirmDelete { indices: Vec<usize> },
    /// Delete worker(s) running.
    Deleting { done: usize, total: usize },
    /// All work finished; showing the summary.
    Done,
}

/// Which column the results list is sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortColumn {
    Size,
    Path,
    Modified,
}

/// Sort direction (applies to any [`SortColumn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

/// All events routed through the App's central update function.
#[derive(Debug)]
pub enum AppMessage {
    /// A raw terminal key press (press-kind only).
    Key(crossterm::event::KeyEvent),
    /// Terminal resize.
    Resize(u16, u16),
    /// Result of enumerating fixed NTFS drives.
    DrivesReady(anyhow::Result<Vec<Drive>>),
    /// Live progress from the MFT scan of one volume.
    ScanProgress(ScanProgress),
    /// Final result of the scan across all selected volumes.
    ScanDone(anyhow::Result<Vec<NodeModulesEntry>>),
    /// A single size-computation update.
    SizeMsg(SizeMsg),
    /// Live progress from a delete worker.
    DeleteProgress(crate::delete::DeleteProgress),
    /// All deletes finished.
    DeleteDone(Vec<DeleteSummary>),
}

/// The full TUI application state.
pub struct App {
    /// Original CLI invocation (drives / no_confirm / dry_run / force / cwd / no_tui).
    pub cli: Cli,
    /// Current screen.
    pub screen: Screen,
    /// `(drive, selected?)` pairs shown in the Picker.
    pub drives: Vec<(Drive, bool)>,
    /// Last error from drive enumeration, if any.
    pub drives_error: Option<String>,
    /// Most recent live scan progress (per volume).
    pub scan_progress: Option<ScanProgress>,
    /// Discovered entries, in current sort order.
    pub entries: Vec<NodeModulesEntry>,
    /// Cursor row within the (filtered) list.
    pub cursor: usize,
    /// Selected row indices (into the unfiltered `entries`).
    pub selected: HashSet<usize>,
    /// Current filter substring (case-insensitive).
    pub filter: String,
    /// True while the user is typing in the filter box.
    pub filtering: bool,
    /// Active sort column.
    pub sort_col: SortColumn,
    /// Active sort direction.
    pub sort_dir: SortDir,
    /// Number of sizes computed so far.
    pub sizes_done: usize,
    /// Total sizes expected.
    pub sizes_total: usize,
    /// Merged `default_denylist() ++ load_user_denylist()` (empty when `--force`).
    pub denylist: Vec<PathBuf>,
    /// Deletes finished so far.
    pub deleting_done: usize,
    /// Total deletes queued.
    pub deleting_total: usize,
    /// Aggregated per-root delete summaries shown on the Done screen.
    pub delete_summaries: Vec<DeleteSummary>,
    /// Transient status line.
    pub last_message: Option<String>,
    /// Set to true to break the event loop.
    pub should_quit: bool,

    /// Internal scratch: when the Picker's Enter is pressed we stash the chosen
    /// drive letters here so [`App::handle`] (which owns the channel sender) can
    /// spawn the scan worker. Consumed immediately after the key handler returns.
    pending_scan_letters: Option<Vec<char>>,
    /// Internal scratch: when a delete is confirmed, the entry indices are stashed
    /// here so [`App::handle`] can spawn the delete worker with the sender in hand.
    pending_delete_indices: Option<Vec<usize>>,
}

impl App {
    /// Build the initial app: Picker screen, denylist computed unless `--force`.
    pub fn new(cli: &Cli) -> Self {
        let denylist = if cli.force {
            Vec::new()
        } else {
            let mut d = util::default_denylist();
            d.extend(util::load_user_denylist());
            d
        };

        Self {
            cli: cli.clone(),
            screen: Screen::Picker,
            drives: Vec::new(),
            drives_error: None,
            scan_progress: None,
            entries: Vec::new(),
            cursor: 0,
            selected: HashSet::new(),
            filter: String::new(),
            filtering: false,
            sort_col: SortColumn::Size,
            sort_dir: SortDir::Desc,
            sizes_done: 0,
            sizes_total: 0,
            denylist,
            deleting_done: 0,
            deleting_total: 0,
            delete_summaries: Vec::new(),
            last_message: None,
            should_quit: false,
            pending_scan_letters: None,
            pending_delete_indices: None,
        }
    }

    // ---- worker spawning -------------------------------------------------

    /// Spawn the initial volumes-enumeration worker.
    pub fn spawn_volumes_worker(&self, tx: &Sender<AppMessage>) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let result = volumes::enumerate_fixed_ntfs();
            let _ = tx.send(AppMessage::DrivesReady(result));
        });
    }

    /// If `--drives` was given on the CLI, start scanning immediately (skip picker).
    pub fn maybe_start_scan_from_cli(&mut self, tx: &Sender<AppMessage>) {
        let Some(drives_spec) = self.cli.drives.clone() else {
            return;
        };
        let letters: Vec<char> = drives_spec
            .split(',')
            .filter_map(|s| s.trim().chars().next())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        if letters.is_empty() {
            return;
        }
        self.screen = Screen::Scanning;
        self.spawn_scan_worker(letters, tx);
    }

    /// Spawn a thread that scans each volume in `letters`, forwarding progress.
    fn spawn_scan_worker(&self, letters: Vec<char>, tx: &Sender<AppMessage>) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut all: Vec<NodeModulesEntry> = Vec::new();
            for letter in letters {
                // scan_volume takes its own progress sender; forward each event
                // onto our AppMessage channel via a small bridge thread.
                let (ptx, prx) = crossbeam_channel::unbounded::<ScanProgress>();
                let fwd = tx.clone();
                std::thread::spawn(move || {
                    while let Ok(p) = prx.recv() {
                        let _ = fwd.send(AppMessage::ScanProgress(p));
                    }
                });
                match mft::scan_volume(letter, ptx) {
                    Ok(mut entries) => all.append(&mut entries),
                    Err(e) => {
                        let _ = tx.send(AppMessage::ScanDone(Err(anyhow::anyhow!(
                            "scan of {letter}: {e}"
                        ))));
                        return;
                    }
                }
            }
            let _ = tx.send(AppMessage::ScanDone(Ok(all)));
        });
    }

    /// Spawn the size-computation worker right after a successful scan.
    fn spawn_size_worker(&self, tx: &Sender<AppMessage>) {
        // Skip reparse entries — their on-disk size would follow the link.
        let jobs: Vec<(u64, PathBuf)> = self
            .entries
            .iter()
            .filter(|e| !e.is_reparse)
            .map(|e| (e.file_ref, e.full_path.clone()))
            .collect();
        // Bridge: compute_sizes emits SizeMsg on its own typed channel; a
        // forwarder thread re-wraps each onto the App channel as AppMessage.
        let (stx, srx) = crossbeam_channel::unbounded::<SizeMsg>();
        let fwd = tx.clone();
        std::thread::spawn(move || {
            while let Ok(m) = srx.recv() {
                let _ = fwd.send(AppMessage::SizeMsg(m));
            }
        });
        std::thread::spawn(move || {
            size::compute_sizes(jobs, stx);
        });
    }

    /// Spawn delete workers for the selected entries.
    fn spawn_delete_worker(&mut self, indices: Vec<usize>, tx: &Sender<AppMessage>) {
        // Descending path-length so children are removed before parents
        // (avoids "not found" cascades when a selected parent contains a
        // selected child).
        let mut items: Vec<(PathBuf, bool)> = indices
            .into_iter()
            .map(|i| {
                let e = &self.entries[i];
                (e.full_path.clone(), e.is_reparse)
            })
            .collect();
        items.sort_by(|a, b| b.0.as_os_str().len().cmp(&a.0.as_os_str().len()));

        let total = items.len();
        self.deleting_done = 0;
        self.deleting_total = total;
        self.screen = Screen::Deleting { done: 0, total };

        let tx = tx.clone();
        // Bridge: delete_tree emits DeleteProgress on its own typed channel.
        let (dtx, drx) = crossbeam_channel::unbounded::<crate::delete::DeleteProgress>();
        let fwd = tx.clone();
        std::thread::spawn(move || {
            while let Ok(p) = drx.recv() {
                let _ = fwd.send(AppMessage::DeleteProgress(p));
            }
        });
        std::thread::spawn(move || {
            let mut summaries: Vec<DeleteSummary> = Vec::new();
            for (path, is_reparse) in items {
                let summary = if is_reparse {
                    // Don't descend a reparse point — just record it as skipped.
                    DeleteSummary {
                        root: path,
                        was_reparse: true,
                        ..Default::default()
                    }
                } else {
                    delete::delete_tree(&path, Some(dtx.clone()))
                };
                summaries.push(summary);
            }
            let _ = tx.send(AppMessage::DeleteDone(summaries));
        });
    }

    // ---- central update ---------------------------------------------------

    /// Central update: mutate state, possibly transition screens / spawn workers.
    pub fn handle(&mut self, msg: AppMessage, tx: &Sender<AppMessage>) {
        match msg {
            AppMessage::Key(k) => self.handle_key(k),
            AppMessage::Resize(_, _) => { /* ratatui re-reads size on each draw */ }
            AppMessage::DrivesReady(res) => self.on_drives_ready(res),
            AppMessage::ScanProgress(p) => self.scan_progress = Some(p),
            AppMessage::ScanDone(res) => self.on_scan_done(res, tx),
            AppMessage::SizeMsg(m) => self.on_size_msg(m),
            AppMessage::DeleteProgress(p) => self.on_delete_progress(p),
            AppMessage::DeleteDone(summaries) => self.on_delete_done(summaries),
        }

        // If a key handler requested a scan, spawn it now that we hold `tx`.
        if let Some(letters) = self.pending_scan_letters.take() {
            self.screen = Screen::Scanning;
            self.spawn_scan_worker(letters, tx);
            return;
        }
        // If a key handler confirmed a delete, spawn the delete worker now.
        if let Some(indices) = self.pending_delete_indices.take() {
            self.spawn_delete_worker(indices, tx);
        }
    }

    fn on_drives_ready(&mut self, res: anyhow::Result<Vec<Drive>>) {
        match res {
            Ok(drives) => {
                // Pre-select C: if present (the overwhelmingly common case).
                self.drives = drives
                    .into_iter()
                    .map(|d| {
                        let sel = d.letter == 'C';
                        (d, sel)
                    })
                    .collect();
                if self.drives.is_empty() {
                    self.drives_error = Some("No fixed NTFS drives found.".into());
                }
            }
            Err(e) => {
                self.drives_error = Some(format!("{e}"));
            }
        }
    }

    fn on_scan_done(&mut self, res: anyhow::Result<Vec<NodeModulesEntry>>, tx: &Sender<AppMessage>) {
        self.scan_progress = None;
        match res {
            Ok(mut entries) => {
                // Stamp protected flag from the denylist.
                for e in &mut entries {
                    e.protected = !self.denylist.is_empty()
                        && util::is_protected(&e.full_path, &self.denylist);
                }
                self.entries = entries;
                self.sizes_total = self.entries.iter().filter(|e| !e.is_reparse).count();
                self.sizes_done = 0;
                self.apply_sort();
                self.cursor = 0;
                self.selected.clear();
                self.screen = Screen::Results;
                // Kick off size computation for non-reparse entries.
                if self.sizes_total > 0 {
                    self.spawn_size_worker(tx);
                }
            }
            Err(e) => {
                self.drives_error = Some(format!("Scan failed: {e}"));
                self.screen = Screen::Picker;
            }
        }
    }

    fn on_size_msg(&mut self, m: SizeMsg) {
        match m {
            SizeMsg::Started { entry_ref } => {
                if let Some(e) = self.entry_by_ref_mut(entry_ref) {
                    e.size_state = SizeState::Computing;
                }
            }
            SizeMsg::Done {
                entry_ref,
                bytes,
                mtime,
            } => {
                if let Some(e) = self.entry_by_ref_mut(entry_ref) {
                    e.size = Some(bytes);
                    e.last_modified = mtime;
                    e.size_state = SizeState::Done;
                }
                self.sizes_done = self.sizes_done.saturating_add(1);
                if self.sort_col == SortColumn::Size {
                    self.apply_sort();
                }
            }
            SizeMsg::Failed { entry_ref, .. } => {
                if let Some(e) = self.entry_by_ref_mut(entry_ref) {
                    e.size_state = SizeState::Failed;
                }
                self.sizes_done = self.sizes_done.saturating_add(1);
            }
        }
    }

    fn on_delete_progress(&mut self, p: crate::delete::DeleteProgress) {
        self.last_message =
            Some(format!("deleted {} | failed: {}", p.deleted, p.failed));
    }

    fn on_delete_done(&mut self, summaries: Vec<DeleteSummary>) {
        self.delete_summaries = summaries;
        self.deleting_done = self.deleting_total;
        self.screen = Screen::Done;
    }

    /// Return from the Done screen back to the Results list, so the user can
    /// keep working (delete more, change selection, filter…) without quitting
    /// and rescanning from scratch. Successfully-deleted roots are pruned from
    /// `entries`; roots that had failures are kept so the user can see/retry them.
    fn return_to_results(&mut self) {
        let fully_deleted: HashSet<PathBuf> = self
            .delete_summaries
            .iter()
            .filter(|s| s.failed.is_empty())
            .map(|s| s.root.clone())
            .collect();
        if !fully_deleted.is_empty() {
            self.entries
                .retain(|e| !fully_deleted.contains(&e.full_path));
            self.sizes_total = self.entries.iter().filter(|e| !e.is_reparse).count();
            // Remaining entries are already sized; keep done/total consistent.
            self.sizes_done = self.sizes_total;
        }
        let had_failures = self
            .delete_summaries
            .iter()
            .any(|s| !s.failed.is_empty());
        self.delete_summaries.clear();
        self.selected.clear();
        self.deleting_done = 0;
        self.deleting_total = 0;
        self.clamp_cursor();
        self.screen = Screen::Results;
        self.last_message = Some(if had_failures {
            "Back to results (some items had failures — still listed).".into()
        } else {
            "Back to results.".into()
        });
    }

    // ---- key handling -----------------------------------------------------

    fn handle_key(&mut self, k: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode::*;

        // Filter-mode typing is handled before anything else.
        if self.filtering {
            match k.code {
                Esc | Enter => {
                    self.filtering = false;
                }
                Backspace => {
                    self.filter.pop();
                }
                Char(c) => {
                    self.filter.push(c);
                }
                _ => {}
            }
            self.clamp_cursor();
            return;
        }

        // Global quit (blocked while deleting).
        let is_deleting = matches!(self.screen, Screen::Deleting { .. });
        let ctrl_c = matches!(k.code, Char('c'))
            && k.modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
        if (matches!(k.code, Char('q')) || ctrl_c) && !is_deleting {
            self.should_quit = true;
            return;
        }
        if is_deleting {
            self.last_message = Some("Deletion in progress — please wait.".into());
            return;
        }

        // Dispatch by a Copy tag so we don't hold a borrow of `self.screen`
        // across the `&mut self` key handlers (which would conflict), and so the
        // ConfirmDelete indices are cloned out rather than moved out of the field.
        #[derive(Clone, Copy)]
        enum Active {
            Picker,
            Scanning,
            Results,
            Confirm,
            Deleting,
            Done,
        }
        let active = match &self.screen {
            Screen::Picker => Active::Picker,
            Screen::Scanning => Active::Scanning,
            Screen::Results => Active::Results,
            Screen::ConfirmDelete { .. } => Active::Confirm,
            Screen::Deleting { .. } => Active::Deleting,
            Screen::Done => Active::Done,
        };
        match active {
            Active::Picker => self.key_picker(k),
            Active::Scanning => { /* only quit, handled above */ }
            Active::Results => self.key_results(k),
            Active::Confirm => {
                let indices = match &self.screen {
                    Screen::ConfirmDelete { indices } => indices.clone(),
                    _ => Vec::new(),
                };
                self.key_confirm(k, indices);
            }
            Active::Deleting => {}
            Active::Done => {
                // Esc/b: return to the results list (pruning what was just
                // deleted) instead of forcing a quit + rescan from scratch.
                match k.code {
                    Enter | Char('q') => self.should_quit = true,
                    Esc | Backspace | Char('b') => self.return_to_results(),
                    _ => {}
                }
            }
        }
    }

    fn key_picker(&mut self, k: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode::*;
        let n = self.drives.len();
        match k.code {
            Up | Char('k') => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                }
            }
            Down | Char('j') => {
                if self.cursor + 1 < n {
                    self.cursor += 1;
                }
            }
            Char(' ') => {
                if self.cursor < n {
                    self.drives[self.cursor].1 = !self.drives[self.cursor].1;
                }
            }
            Enter => {
                let selected: Vec<char> = self
                    .drives
                    .iter()
                    .filter(|(_, s)| *s)
                    .map(|(d, _)| d.letter)
                    .collect();
                if selected.is_empty() {
                    self.last_message = Some("Select at least one drive.".into());
                } else {
                    // Defer the actual spawn: handle() will pick this up and
                    // spawn the worker with access to the channel sender.
                    self.pending_scan_letters = Some(selected);
                }
            }
            _ => {}
        }
    }

    fn key_results(&mut self, k: crossterm::event::KeyEvent) {
        use crossterm::event::KeyCode::*;
        let visible = self.filtered_indices();
        let n = visible.len();
        match k.code {
            Up | Char('k') => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                }
            }
            Down | Char('j') => {
                if self.cursor + 1 < n {
                    self.cursor += 1;
                }
            }
            Char(' ') => {
                if let Some(&real_idx) = visible.get(self.cursor) {
                    self.toggle_selected(real_idx);
                }
            }
            Char('a') => {
                for &i in &visible {
                    if !self.entries[i].protected {
                        self.selected.insert(i);
                    }
                }
            }
            Char('A') => {
                self.selected.clear();
            }
            Char('/') => {
                self.filtering = true;
            }
            Char('s') => {
                // Cycle the sort COLUMN, keeping the current direction.
                self.sort_col = match self.sort_col {
                    SortColumn::Size => SortColumn::Path,
                    SortColumn::Path => SortColumn::Modified,
                    SortColumn::Modified => SortColumn::Size,
                };
                self.apply_sort();
            }
            Tab => {
                // Toggle the sort DIRECTION (stateful: recorded in self.sort_dir,
                // so the indicator stays correct and a later size-arrival re-sort
                // honours it instead of reverting, as the old in-place reverse did).
                self.sort_dir = match self.sort_dir {
                    SortDir::Asc => SortDir::Desc,
                    SortDir::Desc => SortDir::Asc,
                };
                self.apply_sort();
            }
            Char('r') => {
                self.entries.clear();
                self.selected.clear();
                self.sizes_done = 0;
                self.sizes_total = 0;
                self.screen = Screen::Picker;
            }
            Char('d') => {
                // Build the delete set from visible + selected, excluding protected.
                let mut indices: Vec<usize> = visible
                    .into_iter()
                    .filter(|i| self.selected.contains(i) && !self.entries[*i].protected)
                    .collect();
                indices.sort();
                if indices.is_empty() {
                    self.last_message = Some("Nothing selected.".into());
                } else if self.cli.no_confirm {
                    self.pending_delete_indices = Some(indices);
                } else {
                    self.screen = Screen::ConfirmDelete { indices };
                }
            }
            _ => {}
        }
    }

    fn key_confirm(&mut self, k: crossterm::event::KeyEvent, indices: Vec<usize>) {
        use crossterm::event::KeyCode::*;
        match k.code {
            Esc => {
                self.screen = Screen::Results;
            }
            Char('d') | Enter => {
                if self.cli.dry_run {
                    let paths: Vec<String> = indices
                        .iter()
                        .map(|i| self.entries[*i].full_path.display().to_string())
                        .collect();
                    self.last_message = Some(format!(
                        "[dry-run] would delete:\n{}",
                        paths.join("\n")
                    ));
                    self.screen = Screen::Results;
                } else {
                    self.pending_delete_indices = Some(indices);
                }
            }
            _ => {}
        }
    }

    // ---- selection helpers ----------------------------------------------

    pub fn toggle_selected(&mut self, real_idx: usize) {
        if self.entries.get(real_idx).map(|e| e.protected).unwrap_or(false) {
            return;
        }
        if self.selected.contains(&real_idx) {
            self.selected.remove(&real_idx);
        } else {
            self.selected.insert(real_idx);
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            (0..self.entries.len()).collect()
        } else {
            let f = self.filter.to_ascii_lowercase();
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.full_path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(&f)
                })
                .map(|(i, _)| i)
                .collect()
        }
    }

    pub fn clamp_cursor(&mut self) {
        let n = self.filtered_indices().len();
        if self.cursor >= n && n > 0 {
            self.cursor = n - 1;
        } else if n == 0 {
            self.cursor = 0;
        }
    }

    /// Stable sort of `entries` by the active column + direction.
    pub fn apply_sort(&mut self) {
        let col = self.sort_col;
        let dir = self.sort_dir;
        self.entries.sort_by(|a, b| cmp_entries(a, b, col, dir));
        self.apply_sort_member_fixup();
        self.clamp_cursor();
    }

    /// After a re-order, rebuild `selected` so indices track the same entries by
    /// their `file_ref` (the stable identity).
    fn apply_sort_member_fixup(&mut self) {
        if self.selected.is_empty() {
            return;
        }
        // Snapshot the refs we currently care about (reading via the indices
        // BEFORE we rebuild the set).
        let wanted_refs: HashSet<u64> = self
            .selected
            .iter()
            .filter_map(|i| self.entries.get(*i).map(|e| e.file_ref))
            .collect();
        let mut new_sel = HashSet::new();
        for (i, e) in self.entries.iter().enumerate() {
            if wanted_refs.contains(&e.file_ref) {
                new_sel.insert(i);
            }
        }
        self.selected = new_sel;
    }

    // ---- small helpers ---------------------------------------------------

    fn entry_by_ref_mut(&mut self, file_ref: u64) -> Option<&mut NodeModulesEntry> {
        self.entries.iter_mut().find(|e| e.file_ref == file_ref)
    }

    /// Total bytes across currently-selected (and non-protected) entries.
    pub fn selected_bytes(&self) -> u64 {
        self.selected
            .iter()
            .filter_map(|i| self.entries.get(*i))
            .filter(|e| !e.protected)
            .filter_map(|e| e.size)
            .sum()
    }
}

// ---- render dispatch -----------------------------------------------------

impl App {
    /// Render the current screen into the given frame.
    pub fn render(&mut self, frame: &mut Frame) {
        match &self.screen {
            Screen::Picker => super::view_picker::render(frame, frame.area(), self),
            Screen::Scanning => super::view_scan::render(frame, frame.area(), self),
            Screen::Results => super::view_results::render(frame, frame.area(), self),
            Screen::ConfirmDelete { indices } => {
                super::view_results::render(frame, frame.area(), self);
                super::view_results::render_confirm(frame, indices.clone(), self);
            }
            Screen::Deleting { done, total } => {
                super::view_results::render_deleting(frame, *done, *total, self);
            }
            Screen::Done => {
                super::view_results::render_done(frame, self);
            }
        }
    }
}

/// Compare two entries by the given column and direction, with a stable
/// `full_path`-ascending tiebreak so equal keys don't shuffle.
///
/// - **Size**: unknown sizes (`None`) always sort **last in both directions**
///   (a naive `unwrap_or(0)` would float unsized entries to the top on Asc).
/// - **Modified**: `None` is treated as the Unix epoch (oldest).
fn cmp_entries(
    a: &NodeModulesEntry,
    b: &NodeModulesEntry,
    col: SortColumn,
    dir: SortDir,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let path_tiebreak = || a.full_path.cmp(&b.full_path);
    match col {
        SortColumn::Size => {
            let primary = match (a.size, b.size) {
                (Some(x), Some(y)) => {
                    if dir == SortDir::Desc {
                        y.cmp(&x)
                    } else {
                        x.cmp(&y)
                    }
                }
                (Some(_), None) => Ordering::Less, // known before unknown
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
            primary.then_with(path_tiebreak)
        }
        SortColumn::Path => {
            let primary = a.full_path.cmp(&b.full_path);
            if dir == SortDir::Desc {
                primary.reverse()
            } else {
                primary
            }
        }
        SortColumn::Modified => {
            let at = a.last_modified.unwrap_or(SystemTime::UNIX_EPOCH);
            let bt = b.last_modified.unwrap_or(SystemTime::UNIX_EPOCH);
            let primary = if dir == SortDir::Desc {
                bt.cmp(&at)
            } else {
                at.cmp(&bt)
            };
            primary.then_with(path_tiebreak)
        }
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use crate::mft::SizeState;
    use std::cmp::Ordering;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn entry(file_ref: u64, size: Option<u64>, path: &str, mtime: Option<SystemTime>) -> NodeModulesEntry {
        NodeModulesEntry {
            full_path: PathBuf::from(path),
            file_ref,
            parent_ref: 0,
            volume_root: PathBuf::from("C:\\"),
            is_reparse: false,
            size,
            size_state: SizeState::Done,
            last_modified: mtime,
            protected: false,
        }
    }

    #[test]
    fn size_desc_largest_first_unknown_last() {
        let big = entry(1, Some(100), "a", None);
        let small = entry(2, Some(10), "b", None);
        let unk = entry(3, None, "c", None);
        // big before small
        assert_eq!(cmp_entries(&big, &small, SortColumn::Size, SortDir::Desc), Ordering::Less);
        // known before unknown
        assert_eq!(cmp_entries(&big, &unk, SortColumn::Size, SortDir::Desc), Ordering::Less);
        assert_eq!(cmp_entries(&unk, &big, SortColumn::Size, SortDir::Desc), Ordering::Greater);
    }

    #[test]
    fn size_asc_smallest_first_but_unknown_still_last() {
        let big = entry(1, Some(100), "a", None);
        let small = entry(2, Some(10), "b", None);
        let unk = entry(3, None, "c", None);
        // Asc: small before big
        assert_eq!(cmp_entries(&small, &big, SortColumn::Size, SortDir::Asc), Ordering::Less);
        // But unknown is STILL last (big before unknown), not floated to top.
        assert_eq!(cmp_entries(&big, &unk, SortColumn::Size, SortDir::Asc), Ordering::Less);
        assert_eq!(cmp_entries(&unk, &small, SortColumn::Size, SortDir::Asc), Ordering::Greater);
    }

    #[test]
    fn path_asc_and_desc() {
        let a = entry(1, None, "C:\\aaa", None);
        let b = entry(2, None, "C:\\bbb", None);
        assert_eq!(cmp_entries(&a, &b, SortColumn::Path, SortDir::Asc), Ordering::Less);
        assert_eq!(cmp_entries(&a, &b, SortColumn::Path, SortDir::Desc), Ordering::Greater);
    }

    #[test]
    fn modified_desc_and_asc_none_is_epoch() {
        let newer = entry(1, None, "a", Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)));
        let older = entry(2, None, "b", Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000)));
        // Desc: newer first
        assert_eq!(cmp_entries(&newer, &older, SortColumn::Modified, SortDir::Desc), Ordering::Less);
        // Asc: older first
        assert_eq!(cmp_entries(&newer, &older, SortColumn::Modified, SortDir::Asc), Ordering::Greater);
    }

    #[test]
    fn equal_size_uses_path_asc_tiebreak() {
        let b_path = entry(1, Some(50), "C:\\bbb", None);
        let a_path = entry(2, Some(50), "C:\\aaa", None);
        // Equal size -> path asc: a_path before b_path, regardless of direction.
        assert_eq!(cmp_entries(&b_path, &a_path, SortColumn::Size, SortDir::Desc), Ordering::Greater);
        assert_eq!(cmp_entries(&b_path, &a_path, SortColumn::Size, SortDir::Asc), Ordering::Greater);
    }
}
