<div align="center">

# 🧹 node_modules_killer

### Find **every** `node_modules` on your Windows disk in seconds — then nuke the ones you don't need.

[![release](https://img.shields.io/github/v/release/Bahtya/node_modules_killer?style=flat-square&label=release)](https://github.com/Bahtya/node_modules_killer/releases)
[![license](https://img.shields.io/github/license/Bahtya/node_modules_killer?style=flat-square)](./LICENSE)
[![stars](https://img.shields.io/github/stars/Bahtya/node_modules_killer?style=flat-square)](https://github.com/Bahtya/node_modules_killer/stargazers)
[![downloads](https://img.shields.io/github/downloads/Bahtya/node_modules_killer/total?style=flat-square)](https://github.com/Bahtya/node_modules_killer/releases)
[![platform](https://img.shields.io/badge/platform-windows--x64-0078D4?style=flat-square&logo=windows11)](#-install)
[![rust](https://img.shields.io/badge/rust-1.95%2B-DEA584?style=flat-square&logo=rust)](#-build-from-source)

A blazing-fast terminal UI that reads the **NTFS Master File Table (MFT)**
directly to locate every `node_modules` directory on a volume — then delete the
ones you no longer need. No more crawling the disk for an hour.

[Install](#-install) · [Usage](#-usage) · [How it works](#-how-it-works) · [Safety](#-safety)

</div>

---

> ℹ️ The executable is called **`nmk`**. Windows-only (NTFS / ReFS).

## 🤔 Why?

`node_modules` folders are storage black holes — you end up with dozens of them,
scattered across old projects, each hundreds of MB. The classic way to find them
is a recursive directory walk, which on a full `C:` can take **10–30 minutes**.

`nmk` skips the walk entirely. It reads the volume's MFT (the index of every file
and folder) via `FSCTL_ENUM_USN_DATA` and resolves full paths from parent
references — a **whole-disk scan in ~15 seconds**, regardless of how deep or how
many files your `node_modules` contain.

Real numbers from a dev machine's `C:`:

| | |
|---|---|
| MFT records scanned | **1,232,475** |
| `node_modules` found | **380** |
| Reclaimable space | **~7 GiB** |
| Scan time | **~15 s** |
| Sizes computed | **380 / 380** (parallel) |

## ✨ Features

- ⚡ **MFT-fast** — full-volume scan in seconds, not minutes. No directory walking.
- 🎛️ **Interactive TUI** — ratatui interface with drive picker, live scan progress, sortable & filterable results.
- 🔢 **Background sizing** — sizes are computed in parallel (rayon) and stream in while you browse.
- 🗂️ **Flexible sorting** — by size / path / modified; cycle the column (`s`) and flip the direction (`Tab`) independently.
- 🛡️ **Safe by default** — denylist protects system & global store paths; junction-aware deletion; dry-run mode.
- 🔐 **Self-elevating** — triggers UAC and re-hosts itself in PowerShell (no bare cmd window).
- 🪶 **Single static binary** — ~1 MB, no runtime dependencies.

## 📸 Screenshots

**Drive picker** — choose which fixed NTFS volumes to scan (C: pre-checked):

```text
┌──────────────────────────────────────────────────────────┐
│             nmk — select NTFS volumes to scan            │
└──────────────────────────────────────────────────────────┘
┌Drives────────────────────────────────────────────────────┐
│▶ [x] C:  Windows    2.0 GiB / 149.0 GiB free  [NTFS]    │
│  [ ] D:  Data     167.9 GiB / 325.7 GiB free  [NTFS]    │
│                                                          │
└──────────────────────────────────────────────────────────┘
          ↑/↓ move · Space toggle · Enter scan · q quit
```

**Results** — sorted, sized, selectable; protected paths are locked:

```text
379 found | 5 selected (~1.2 GiB) | sizes 379/379  [sort: size↓]
 SEL  PATH                                                SIZE      MODIFIED
▶ x   C:\Users\you\projects\app\node_modules              468.7 Mi  2026-06-22
      C:\Users\you\.vscode\extensions\X\node_modules       323.8 Mi  2026-01-13  protected
  x   C:\Users\you\projects\mono\packages\a\node_modules   195.9 Mi  2026-06-17
      C:\Users\you\projects\old-thing\node_modules         134.2 Mi  2026-06-10
      ...
↑/↓ move · Space sel · a all · / filter · s sort · Tab flip dir · d delete · q quit
```

**Confirm modal** (redesigned for large selections) — summary + the N largest,
with the action footer always visible:

```text
╔Confirm PERMANENT delete══════════════════════════════╗
║PERMANENTLY delete 237 folders  (~2.69 GiB / 2.69 GiB)║
║NOT sent to Recycle Bin — this cannot be undone.      ║
║                                                      ║
║468.7 MiB  C:\Users\you\projects\app\node_modules      ║
║323.8 MiB  C:\Users\you\.vscode\extensions\X\node_modu ║
║...                                                   ║
║  … and 229 more  (892.1 MiB)                         ║
║                                                      ║
║[d]/Enter delete   ·   Esc cancel                     ║
╚══════════════════════════════════════════════════════╝
```

## 🚀 Install

### Option A — prebuilt binary (recommended)

Download `nmk-v*-windows-x64.exe` from the
[latest release](https://github.com/Bahtya/node_modules_killer/releases),
rename it to `nmk.exe` if you like, and run it. (A `.sha256` checksum is provided
next to each binary.)

### Option B — build from source

Requires the [Rust toolchain](https://rustup.rs) (1.95+, MSVC target) and Windows.

```bash
git clone https://github.com/Bahtya/node_modules_killer.git
cd node_modules_killer
cargo build --release
# binary: target\release\nmk.exe
```

## 🎬 Usage

Just run it — it will request administrator privileges (required to read the MFT),
then drop you into the TUI:

```
nmk.exe
```

### Keybindings

| Key | Action |
|---|---|
| `↑` / `↓` (or `k` / `j`) | Move cursor |
| `Space` | Toggle selection |
| `a` / `A` | Select all visible / clear |
| `/` | Filter by substring (`Enter`/`Esc` to finish) |
| `s` | Cycle sort column (size → path → modified) |
| `Tab` | Flip sort direction (asc ↔ desc) |
| `d` | Delete selected (opens confirm modal) |
| `Esc` / `b` | Back to results after a delete (prunes deleted entries) |
| `r` | Rescan |
| `q` / `Ctrl+C` | Quit |

### CLI flags

```
nmk [OPTIONS]

      --drives <LETTERS>   Restrict the scan, e.g. `C` or `C,D,E` (default: all fixed NTFS)
      --dry-run            Simulate: scan & size as usual, but don't delete
      --no-confirm         Skip the delete-confirmation prompt
      --force              Delete protected-by-default paths (use with care)
      --no-tui             Non-interactive: print a sorted table and exit
  -h, --help               Print help
```

Scripted / headless listing:

```bash
nmk.exe --no-tui --drives C
```

## 🧠 How it works

1. **Read the MFT.** `nmk` opens the volume handle `\\.\C:` and calls
   `DeviceIoControl` with `FSCTL_ENUM_USN_DATA` to page through every record on
   the volume (via the [`usn-journal-rs`](https://crates.io/crates/usn-journal-rs)
   crate, which handles the cursor + `ERROR_HANDLE_EOF` paging).
2. **Two-pass path resolution.** Each `USN_RECORD` only carries a filename and a
   *parent file reference* — not a full path. So pass 1 builds a map of every
   directory `{file_ref → (name, parent_ref)}` (directories only — only they can
   be ancestors), and pass 2 walks the parent chain up to the root for each
   `node_modules` candidate.
3. **Root detection.** A file reference is 64 bits: the **low 48 bits are the MFT
   index**, the high 16 are a reuse sequence number. The root directory is MFT
   index `5`, so `nmk` masks the sequence before comparing — a detail that's easy
   to get wrong (and was, originally).
4. **Parallel sizing.** Folder sizes are summed with a rayon parallel walk that
   **never descends into reparse points**, so pnpm junctions aren't double-counted.

## 🛡️ Safety

`nmk` deletes **permanently** (not the Recycle Bin), so it's defensive by design:

- **Denylist** — `C:\Windows`, `C:\Program Files*`, global npm/pnpm/yarn stores
  are marked `protected` and can't be selected (override with `--force`).
- **Junction-aware** — pnpm links inside `node_modules` are detected and only the
  *link* is removed, never followed (your global store stays intact).
- **Long paths** — every path gets the `\\?\` extended-length prefix, so
  `node_modules` deeper than 260 chars still delete.
- **Read-only & locked files** — read-only bits are cleared; per-item failures are
  collected and the rest of the tree is still removed.
- **Dry-run** — `--dry-run` runs the whole flow without deleting anything.

A unit test creates a real junction and asserts the **target survives** deletion.

## 🙏 Acknowledgements

- [`usn-journal-rs`](https://github.com/wangfu91/usn-journal-rs) — safe NTFS MFT / USN access.
- [`ratatui`](https://github.com/ratatui/ratatui) + [`crossterm`](https://github.com/crossterm-rs/crossterm) — the TUI.
- [npkill](https://github.com/voidcosmos/npkill) — the original inspiration (this is the MFT-fast, Windows-native take).

## 📄 License

[MIT](./LICENSE) © Bahtya

