//! nmk — node_modules killer.
//!
//! Reads the NTFS Master File Table to locate every `node_modules` directory on disk in seconds,
//! then drives an interactive TUI for selecting and permanently deleting them.
//!
//! Reading the MFT requires Administrator privileges, so on launch we self-elevate via UAC if not
//! already elevated, preserving the original working directory (UAC resets it to system32).

#![allow(dead_code)]

mod cli;
mod delete;
mod elevate;
mod mft;
mod size;
mod tui;
mod util;
mod volumes;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse_args();

    // Restore cwd — the UAC relaunch resets the elevated process's cwd to system32,
    // so the non-elevated launcher captured it and passed it back via --cwd.
    if let Some(cwd) = &cli.cwd {
        let _ = std::env::set_current_dir(cwd);
    }

    // Ensure Administrator. If not elevated, re-launch ourselves elevated and exit.
    // --no-elevate skips this (for driving the TUI inside a multiplexer in tests).
    if !cli.no_elevate && !elevate::is_elevated() {
        let mut extra: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| !a.starts_with("--cwd"))
            .collect();
        if let Ok(cwd) = std::env::current_dir() {
            extra.push("--cwd".to_string());
            extra.push(cwd.to_string_lossy().into_owned());
        }
        // relaunch_self never returns.
        elevate::relaunch_self(&extra);
    }

    if cli.no_tui {
        return run_plain(&cli);
    }
    tui::run(cli)
}

/// Non-interactive mode: scan, compute sizes, print a sorted table. No deletion here
/// (deletion is a TUI-only action). Useful for headless inspection and quick verification.
fn run_plain(cli: &cli::Cli) -> anyhow::Result<()> {
    use crossbeam_channel::{unbounded, RecvTimeoutError};

    let letters: Vec<char> = match cli.selected_drive_letters() {
        Some(v) => v,
        None => {
            eprintln!("Enumerating fixed NTFS volumes ...");
            let drives = volumes::enumerate_fixed_ntfs()?;
            if drives.is_empty() {
                eprintln!("No fixed NTFS volumes found.");
                return Ok(());
            }
            for d in &drives {
                eprintln!(
                    "  {}: {} ({}, {} free of {})",
                    d.letter,
                    d.label,
                    d.fs,
                    util::format_bytes(d.free_bytes),
                    util::format_bytes(d.total_bytes)
                );
            }
            drives.iter().map(|d| d.letter).collect()
        }
    };
    if letters.is_empty() {
        eprintln!("No drives selected.");
        return Ok(());
    }

    // ---- Scan each volume (sequential; progress streamed to stderr). ----
    let mut all: Vec<mft::NodeModulesEntry> = Vec::new();
    for letter in &letters {
        eprintln!("\nScanning {letter}: (reading MFT) ...");
        let (ptx, prx) = unbounded::<mft::ScanProgress>();
        let l = *letter;
        let handle = std::thread::spawn(move || mft::scan_volume(l, ptx));
        while !handle.is_finished() {
            if let Ok(p) = prx.try_recv() {
                eprint!("\r  records: {:>10} | node_modules found: {:>6}   ", p.records_seen, p.found);
                let _ = std::io::Write::flush(&mut std::io::stderr());
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        while let Ok(p) = prx.try_recv() {
            eprint!("\r  records: {:>10} | node_modules found: {:>6}   ", p.records_seen, p.found);
        }
        match handle.join() {
            Ok(Ok(v)) => {
                eprintln!("\n  {l}: found {} node_modules directories", v.len());
                all.extend(v);
            }
            Ok(Err(e)) => eprintln!("\n  {l}: scan failed: {e:#}"),
            Err(_) => eprintln!("\n  {l}: scan thread panicked"),
        }
    }

    if all.is_empty() {
        eprintln!("\nNo node_modules found on the scanned volumes.");
        return Ok(());
    }

    // ---- Compute sizes in the background (rayon). ----
    let work: Vec<(u64, PathBuf)> = all
        .iter()
        .filter(|e| !e.is_reparse)
        .map(|e| (e.file_ref, e.full_path.clone()))
        .collect();
    let total = work.len();
    eprintln!("\nComputing sizes for {total} node_modules ...");
    let (stx, srx) = unbounded::<size::SizeMsg>();
    let handle = std::thread::spawn(move || size::compute_sizes(work, stx));

    let mut sizes: HashMap<u64, (u64, Option<SystemTime>)> = HashMap::new();
    let mut failed: HashMap<u64, String> = HashMap::new();
    let mut done = 0usize;
    loop {
        match srx.recv_timeout(Duration::from_millis(120)) {
            Ok(size::SizeMsg::Done { entry_ref, bytes, mtime }) => {
                sizes.insert(entry_ref, (bytes, mtime));
                done += 1;
                eprint!("\r  sized {done}/{total}   ");
                let _ = std::io::Write::flush(&mut std::io::stderr());
            }
            Ok(size::SizeMsg::Failed { entry_ref, why }) => {
                failed.insert(entry_ref, why);
                done += 1;
            }
            Ok(size::SizeMsg::Started { .. }) => {}
            Err(RecvTimeoutError::Timeout) => {
                if handle.is_finished() {
                    // drain anything left, then stop.
                    while let Ok(m) = srx.try_recv() {
                        match m {
                            size::SizeMsg::Done { entry_ref, bytes, mtime } => {
                                sizes.insert(entry_ref, (bytes, mtime));
                                done += 1;
                            }
                            size::SizeMsg::Failed { entry_ref, why } => {
                                failed.insert(entry_ref, why);
                                done += 1;
                            }
                            size::SizeMsg::Started { .. } => {}
                        }
                    }
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = handle.join();
    eprintln!();

    // ---- Merge sizes and print a sorted table to stdout. ----
    for e in all.iter_mut() {
        if let Some((bytes, mtime)) = sizes.get(&e.file_ref) {
            e.size = Some(*bytes);
            e.size_state = mft::SizeState::Done;
            e.last_modified = *mtime;
        } else if failed.contains_key(&e.file_ref) {
            e.size_state = mft::SizeState::Failed;
        }
    }

    all.sort_by(|a, b| b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)));

    println!(
        "\n{:>10}  {:<12}  {}",
        "SIZE", "MODIFIED", "PATH"
    );
    println!("{}", "-".repeat(78));
    let mut grand: u64 = 0;
    for e in &all {
        let size_str = if let Some(b) = e.size {
            grand += b;
            util::format_bytes(b)
        } else if e.size_state == mft::SizeState::Failed {
            "ERR".to_string()
        } else {
            "?".to_string()
        };
        let mtime_str = e
            .last_modified
            .map(|t| {
                chrono::DateTime::<chrono::Local>::from(t)
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .unwrap_or_default();
        let tag = if e.is_reparse { " [link]" } else { "" };
        println!("{:>10}  {:<12}  {}{}", size_str, mtime_str, e.full_path.display(), tag);
    }
    println!("{}", "-".repeat(78));
    println!(
        "{}/{} sized, total {}, {} failed",
        done,
        total,
        util::format_bytes(grand),
        failed.len()
    );

    Ok(())
}
