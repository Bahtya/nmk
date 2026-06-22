// Spike: verify the real usn-journal-rs API + the two-pass path-resolution
// algorithm before building the full TUI on top of it.
//
// Usage: nmk_spike [drive_letter]   (must run as Administrator)

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use usn_journal_rs::volume::Volume;

fn main() -> anyhow::Result<()> {
    let letter = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "C".to_string());
    let c = letter.chars().next().unwrap().to_ascii_uppercase();

    println!("Opening MFT for drive {c}: ...");
    let volume = Volume::from_drive_letter(c)?;
    let mft = volume.mft();
    println!("Opened. Iterating MFT (this takes a few seconds)...");

    // Pass 1: only directories can be parents, so keep only dirs in the map.
    type DirMap = HashMap<u64, (OsString, u64)>; // fid -> (name, parent_fid)
    let mut dirs: DirMap = HashMap::new();
    let mut candidates: Vec<(u64, bool)> = Vec::new(); // (fid, is_reparse)
    let mut records = 0u64;
    let mut errors = 0u64;

    for r in mft.iter() {
        records += 1;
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
                let is_reparse = e.file_attributes & 0x400 != 0; // FILE_ATTRIBUTE_REPARSE_POINT
                candidates.push((e.fid, is_reparse));
            }
        }
    }

    let reparse_count = candidates.iter().filter(|(_, r)| *r).count();
    println!(
        "records={records}, dirs={}, errors={errors}, node_modules candidates={} (reparse={reparse_count})",
        dirs.len(),
        candidates.len()
    );

    // Pass 2: walk parent chain to root (fid 5) for each candidate.
    let root = PathBuf::from(format!("{c}:\\"));
    let mut resolved = 0;
    for (fid, is_reparse) in &candidates {
        if let Some(p) = resolve_chain(*fid, &dirs, &root) {
            resolved += 1;
            if resolved <= 15 {
                let tag = if *is_reparse { " [REPARSE]" } else { "" };
                println!("  {}{tag}", p.display());
            }
        }
    }
    println!("resolved {resolved}/{} candidates", candidates.len());

    Ok(())
}

fn resolve_chain(start: u64, dirs: &HashMap<u64, (OsString, u64)>, root: &Path) -> Option<PathBuf> {
    let mut parts: Vec<OsString> = Vec::new();
    let mut cur = start;
    for _ in 0..64 {
        if cur == 5 {
            break; // NTFS root directory
        }
        let (name, parent) = dirs.get(&cur)?.clone();
        parts.push(name);
        cur = parent;
    }
    if cur != 5 {
        return None; // never reached root
    }
    parts.reverse();
    let mut p = root.to_path_buf();
    for n in parts {
        p.push(n);
    }
    Some(p)
}
