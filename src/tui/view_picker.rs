//! Picker screen: choose which fixed NTFS volumes to scan.

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

use crate::tui::App;
use crate::util::format_bytes;

/// Render the Picker screen into `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .constraints([Constraint::Length(3), Constraint::Min(1), Constraint::Length(3)])
        .split(area);

    // Title bar.
    let title = Paragraph::new("nmk — select NTFS volumes to scan")
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(title, chunks[0]);

    // Drive list.
    let items: Vec<ListItem> = app
        .drives
        .iter()
        .map(|(d, sel)| {
            let mark = if *sel { "[x]" } else { "[ ]" };
            let line = Line::from(vec![
                Span::raw(format!("{mark} ")),
                Span::styled(
                    format!("{}:", d.letter),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!(
                    "  {}  {} / {} free  [{}]",
                    if d.label.is_empty() { "(no label)" } else { &d.label },
                    format_bytes(d.free_bytes),
                    format_bytes(d.total_bytes),
                    d.fs,
                )),
            ]);
            ListItem::new(line)
        })
        .collect();

    let mut state = ListState::default();
    if !app.drives.is_empty() {
        state.select(Some(app.cursor.min(app.drives.len() - 1)));
    }

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title("Drives"))
        .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");
    frame.render_stateful_widget(list, chunks[1], &mut state);

    // Footer / status.
    let status = if let Some(err) = &app.drives_error {
        format!("error: {err}")
    } else if let Some(msg) = &app.last_message {
        msg.clone()
    } else {
        "↑/↓ move · Space toggle · Enter scan · q quit".to_string()
    };
    let footer = Paragraph::new(status).alignment(Alignment::Center);
    frame.render_widget(footer, chunks[2]);
}
