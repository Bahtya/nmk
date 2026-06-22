//! Results screen: a Table of discovered `node_modules` plus the ConfirmDelete,
//! Deleting, and Done overlays.
//!
//! Pure render functions — they read `&App` (or `&mut App` for transient list
//! state) and never mutate persistent state.

use chrono::{DateTime, Local};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Paragraph, Row, Table, TableState,
};
use ratatui::Frame;

use crate::mft::SizeState;
use crate::tui::App;
use crate::util::{format_bytes, truncate_path_middle};

/// Render the Results table into `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let visible = app.filtered_indices();

    // Header line: counts + sizes-done status.
    let sort_arrow = if app.sort_dir == crate::tui::SortDir::Desc {
        "↓"
    } else {
        "↑"
    };
    let sort_col_name = match app.sort_col {
        crate::tui::SortColumn::Size => "size",
        crate::tui::SortColumn::Path => "path",
        crate::tui::SortColumn::Modified => "modified",
    };
    let header_text = format!(
        "{} found | {} selected (~{}) | sizes {}/{}  [sort: {sort_col_name}{sort_arrow}]",
        app.entries.len(),
        app.selected.len(),
        format_bytes(app.selected_bytes()),
        app.sizes_done,
        app.sizes_total,
    );

    // Optional filter input line.
    let filter_lines = if app.filtering {
        let n = if app.filter.is_empty() { 0 } else { 1 };
        vec![Line::from(vec![
            Span::raw("filter: "),
            Span::styled(
                if app.filter.is_empty() {
                    "(type to filter, Enter/Esc to finish)".to_string()
                } else {
                    format!("{}  [{} match]", app.filter, n)
                },
                Style::default().fg(Color::Yellow),
            ),
        ])]
    } else if !app.filter.is_empty() {
        vec![Line::from(vec![
            Span::raw("filter: "),
            Span::styled(app.filter.clone(), Style::default().fg(Color::Yellow)),
            Span::raw("  (/ to edit)"),
        ])]
    } else {
        Vec::new()
    };

    let header_height = 1 + filter_lines.len() as u16 + 1; // top header + filter + footer
    let footer_height = 1;
    let table_height = area
        .height
        .saturating_sub(header_height)
        .saturating_sub(footer_height);

    let chunks = Layout::default()
        .constraints([
            Constraint::Length(1),
            Constraint::Length(filter_lines.len() as u16 + 1),
            Constraint::Min(table_height),
            Constraint::Length(footer_height),
        ])
        .split(area);

    // 1. Count header.
    frame.render_widget(
        Paragraph::new(header_text).style(Style::default().add_modifier(Modifier::BOLD)),
        chunks[0],
    );

    // 2. Filter line (or blank spacer).
    if filter_lines.is_empty() {
        frame.render_widget(Paragraph::new(""), chunks[1]);
    } else {
        frame.render_widget(Paragraph::new(filter_lines), chunks[1]);
    }

    // 3. Table.
    // Compute the path column width from the available area. 4 columns plus the
    // checkbox; the path column absorbs the remainder.
    let sel_w = 4;
    let size_w = 9;
    let mod_w = 11;
    let status_w = 10;
    let path_w = chunks[2]
        .width
        .saturating_sub(sel_w + size_w + mod_w + status_w + 6 /* borders/padding */)
        .max(10);

    let header_row = Row::new(vec!["SEL", "PATH", "SIZE", "MODIFIED", "STATUS"])
        .style(Style::default().add_modifier(Modifier::BOLD))
        .height(1);

    let rows: Vec<Row> = visible
        .iter()
        .map(|&real_idx| {
            let e = &app.entries[real_idx];
            let sel = if app.selected.contains(&real_idx) {
                "x"
            } else {
                " "
            };
            let path_str = truncate_path_middle(
                &e.full_path.to_string_lossy(),
                path_w.max(8) as usize,
            );
            let size_str = match e.size_state {
                SizeState::Pending => "…".to_string(),
                SizeState::Computing => "…".to_string(),
                SizeState::Failed => "ERR".to_string(),
                SizeState::Done => match e.size {
                    Some(b) => format_bytes(b),
                    None => "?".to_string(),
                },
            };
            let mod_str = e
                .last_modified
                .map(|t| {
                    DateTime::<Local>::from(t).format("%Y-%m-%d").to_string()
                })
                .unwrap_or_else(|| "—".to_string());
            let status_str = if e.protected {
                "protected"
            } else if e.is_reparse {
                "link"
            } else {
                ""
            };

            let mut row = Row::new(vec![
                sel.to_string(),
                path_str,
                size_str,
                mod_str,
                status_str.to_string(),
            ]);
            if e.protected {
                row = row.style(Style::default().fg(Color::Red));
            } else if e.is_reparse {
                row = row.style(Style::default().fg(Color::DarkGray));
            }
            row
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(sel_w as u16),
            Constraint::Min(path_w as u16),
            Constraint::Length(size_w as u16),
            Constraint::Length(mod_w as u16),
            Constraint::Length(status_w as u16),
        ],
    )
    .header(header_row)
    .row_highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
    .highlight_symbol("▶ ");

    let mut state = TableState::default();
    // Map the filtered-list cursor to a row index within `rows`.
    if !visible.is_empty() {
        state.select(Some(app.cursor.min(visible.len() - 1)));
    }
    frame.render_stateful_widget(table, chunks[2], &mut state);

    // 4. Footer.
    let footer = "↑/↓ move · Space sel · a all · A clear · / filter · s sort col · Tab flip dir · d delete · r rescan · q quit";
    frame.render_widget(
        Paragraph::new(footer).alignment(Alignment::Center),
        chunks[3],
    );
}

// ---- overlays -----------------------------------------------------------

/// Centered helper: produce a Rect of `w`x`h` in the middle of `area`.
fn centered_rect(area: Rect, w: u16, h: u16) -> Rect {
    let pop_x = Layout::default()
        .direction(ratatui::layout::Direction::Horizontal)
        .constraints([
            Constraint::Length(area.width.saturating_sub(w) / 2),
            Constraint::Min(w),
            Constraint::Length(area.width.saturating_sub(w) / 2),
        ])
        .split(area);
    let pop_y = Layout::default()
        .direction(ratatui::layout::Direction::Vertical)
        .constraints([
            Constraint::Length(area.height.saturating_sub(h) / 2),
            Constraint::Min(h),
            Constraint::Length(area.height.saturating_sub(h) / 2),
        ])
        .split(area);
    Rect {
        x: pop_x[1].x,
        y: pop_y[1].y,
        width: pop_x[1].width.min(w),
        height: pop_y[1].height.min(h),
    }
}

/// Render the ConfirmDelete modal over the results table.
///
/// Redesigned for the many-selection case: instead of listing every selected
/// path in a fixed 70×10 box (paths overflowed the border, the confirm hint was
/// pushed off-screen, and there was no indication of how much was hidden), it
/// shows a compact **summary + the N largest** entries, truncates each path to
/// fit the box width, reports "… and M more", and pins the action footer at the
/// bottom by sizing the box height to its content (capped at the terminal).
pub fn render_confirm(frame: &mut Frame, indices: Vec<usize>, app: &App) {
    let area = frame.area();

    // Selected entries, largest first (the most impactful to surface).
    let mut sel: Vec<_> = indices.iter().filter_map(|i| app.entries.get(*i)).collect();
    sel.sort_by(|a, b| b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)));
    let count = sel.len();
    let total: u64 = sel.iter().filter_map(|e| e.size).sum();
    let gib = total as f64 / 1_073_741_824.0;

    // Sizing: cap width, derive the path budget; height grows with content.
    const SIZE_COL: usize = 10;
    const TOPN: usize = 8;
    let w = 80u16.min(area.width.saturating_sub(4)).max(48);
    let inner_w = (w as usize).saturating_sub(2); // inside the borders
    let path_max = inner_w.saturating_sub(SIZE_COL + 3).max(10);
    let top_n = count.min(TOPN);
    let remaining = count.saturating_sub(top_n);
    let rest_total: u64 = sel.iter().skip(top_n).filter_map(|e| e.size).sum();

    let red = Style::default().fg(Color::Red).add_modifier(Modifier::BOLD);
    let yellow = Style::default().fg(Color::Yellow);
    let dim = Style::default().add_modifier(Modifier::DIM);

    let mut lines: Vec<Line> = Vec::new();
    if count == 0 {
        lines.push(Line::styled("Nothing selected.", yellow));
    } else {
        lines.push(Line::styled(
            format!(
                "PERMANENTLY delete {} folders  (~{:.2} GiB / {})",
                count,
                gib,
                format_bytes(total),
            ),
            red,
        ));
        lines.push(Line::styled(
            "NOT sent to Recycle Bin — this cannot be undone.",
            yellow,
        ));
        lines.push(Line::raw(""));
        for e in sel.iter().take(top_n) {
            let size_str = match e.size {
                Some(b) => format_bytes(b),
                None => "?".to_string(),
            };
            let path_str = truncate_path_middle(&e.full_path.to_string_lossy(), path_max);
            lines.push(Line::from(vec![
                Span::raw(format!("{size_str:>SIZE_COL$}  ")),
                Span::raw(path_str),
            ]));
        }
        if remaining > 0 {
            lines.push(Line::styled(
                format!("  … and {remaining} more  ({})", format_bytes(rest_total)),
                dim,
            ));
        }
    }
    // Pinned footer — always the last line, so sizing height to content keeps it visible.
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        "[d]/Enter delete   ·   Esc cancel",
        Style::default().add_modifier(Modifier::BOLD),
    ));

    let h = (lines.len() as u16 + 2).min(area.height.saturating_sub(4));
    let modal_area = centered_rect(area, w, h);
    let block = Block::default()
        .title("Confirm PERMANENT delete")
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Red));
    let para = Paragraph::new(lines).block(block);
    frame.render_widget(Clear, modal_area);
    frame.render_widget(para, modal_area);
}

/// Full-screen Deleting overlay with a live progress count.
pub fn render_deleting(frame: &mut Frame, done: usize, total: usize, app: &App) {
    let area = frame.area();
    let pct = if total == 0 {
        0
    } else {
        ((done as u64 * 100) / total as u64).min(100) as u16
    };
    let body = format!(
        "Deleting… {done}/{total} ({pct}%)\n\nDO NOT close this window — the terminal will be restored when finished.\n\n{}",
        app.last_message.clone().unwrap_or_default(),
    );
    let block = Block::default()
        .title("Deleting")
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(Color::Yellow));
    let para = Paragraph::new(body)
        .block(block)
        .alignment(Alignment::Center);
    frame.render_widget(Clear, area);
    frame.render_widget(para, area);
}

/// Done screen: aggregate delete summary.
pub fn render_done(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let mut deleted_bytes: u64 = 0;
    let mut deleted_files: u64 = 0;
    let mut deleted_dirs: u64 = 0;
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut reparse_skipped = 0usize;
    for s in &app.delete_summaries {
        deleted_bytes += s.deleted_bytes;
        deleted_files += s.deleted_files;
        deleted_dirs += s.deleted_dirs;
        if s.was_reparse {
            reparse_skipped += 1;
        }
        for (p, why) in &s.failed {
            failed.push((p.display().to_string(), why.clone()));
        }
    }

    let mut body = format!(
        "Deleted {} files / {} dirs in {} root(s).\nFreed ~{}.\n",
        deleted_files,
        deleted_dirs,
        app.delete_summaries.len(),
        format_bytes(deleted_bytes),
    );
    if reparse_skipped > 0 {
        body.push_str(&format!("{reparse_skipped} reparse-point root(s) skipped (link only).\n"));
    }
    if failed.is_empty() {
        body.push_str("\nNo failures.");
    } else {
        body.push_str(&format!("\n{} failure(s):\n", failed.len()));
        for (p, why) in failed.iter().take(20) {
            body.push_str(&format!("  {p} — {why}\n"));
        }
    }
    body.push_str("\n[Esc] / [b] back to results   ·   [Enter] / [q] quit");

    let block = Block::default()
        .title("Done")
        .borders(Borders::ALL)
        .border_type(BorderType::Double);
    let para = Paragraph::new(body).block(block);
    frame.render_widget(para, area);
}
