//! Scanning screen: live MFT scan progress (records seen, entries found).

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, Gauge, Paragraph};
use ratatui::Frame;

use crate::tui::App;

/// Render the Scanning screen into `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .constraints([Constraint::Percentage(40), Constraint::Min(1), Constraint::Length(3)])
        .split(area);

    let header = Paragraph::new("nmk — scanning MFT (this can take a few seconds…)")
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, chunks[0]);

    if let Some(p) = &app.scan_progress {
        let body = format!(
            "Volume {letter}:\n  records seen : {seen}\n  node_modules found: {found}",
            letter = p.volume,
            seen = p.records_seen,
            found = p.found,
        );
        let para = Paragraph::new(body)
            .block(Block::default().borders(Borders::ALL).title("Progress"));
        frame.render_widget(para, chunks[1]);

        // An indeterminate-looking gauge that ticks with records_seen.
        let pct = ((p.records_seen % 1000) as u64 * 100 / 1000).min(100) as u16;
        let gauge = Gauge::default()
            .block(Block::default().borders(Borders::ALL).title("working"))
            .gauge_style(Style::default().fg(Color::Cyan))
            .percent(pct);
        frame.render_widget(gauge, chunks[2]);
    } else {
        let para = Paragraph::new("Starting scan…")
            .block(Block::default().borders(Borders::ALL).title("Progress"));
        frame.render_widget(para, chunks[1]);
    }
}
