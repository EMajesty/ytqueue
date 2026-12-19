use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Paragraph, Row, Table, Wrap,
};

use crate::app::{App, InputMode, LogView};
use crate::job::{Job, JobStatus, format_duration};
use crate::parser::extract_links;

pub fn render(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let header_inner_width = area.width.saturating_sub(2).max(1);
    let header_lines = build_header_lines(app, header_inner_width as usize);
    let header_content_rows = wrapped_line_count(&header_lines, header_inner_width);
    let raw_header_height = header_content_rows.saturating_add(2);

    let footer_width = area.width.max(1);
    let footer_layout = build_footer_layout(app, footer_width);
    let raw_footer_height = footer_layout.height;

    // Ensure main content retains space even on extremely short terminals.
    let min_main = area.height.min(6);
    let budget = area.height.saturating_sub(min_main);
    let header_height = raw_header_height.min(budget.saturating_sub(1).max(3)).min(area.height);
    let footer_height = raw_footer_height
        .min(budget.saturating_sub(header_height))
        .max(if area.height > header_height { 1 } else { 0 });

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height), // Header (wraps across rows if narrow)
            Constraint::Min(0),                // Main content (Queue + Logs)
            Constraint::Length(footer_height), // Footer (wraps across rows if narrow)
        ])
        .split(area);

    render_header(frame, header_lines, outer[0]);
    render_main(frame, app, outer[1]);
    render_footer(frame, footer_layout, outer[2]);

    match app.mode {
        InputMode::Normal => {}
        InputMode::AddLinks => render_add_links_modal(frame, app),
        InputMode::EditOutputDir => render_output_dir_modal(frame, app),
        InputMode::Help => render_help_modal(frame),
    }
}

fn build_header_lines(app: &App, max_width: usize) -> Vec<Line<'static>> {
    let stats = app.stats();

    let state_span = if app.paused {
        Span::styled(
            " ⏸ PAUSED ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " ● ACTIVE ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    };

    let workers_style = if stats.running > app.max_parallel {
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    };

    let dir_display = app.output_dir.to_string_lossy().into_owned();

    let segments: Vec<Vec<Span<'static>>> = vec![
        vec![
            Span::styled(
                "ytqueue ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            state_span,
        ],
        vec![
            Span::raw("Workers: "),
            Span::styled(
                format!("{}/{}", stats.running, app.max_parallel),
                workers_style,
            ),
            Span::styled(" [-/+]", Style::default().fg(Color::DarkGray)),
        ],
        vec![
            Span::styled(
                format!("Queued: {}", stats.queued),
                Style::default().fg(Color::Yellow),
            ),
            Span::raw("  "),
            Span::styled(
                format!("Done: {}", stats.done),
                Style::default().fg(Color::Green),
            ),
            Span::raw("  "),
            Span::styled(
                format!("Failed: {}", stats.failed),
                if stats.failed > 0 {
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                },
            ),
        ],
        vec![Span::styled(
            format!("Dir: {dir_display}"),
            Style::default().fg(Color::Gray),
        )],
    ];

    pack_segments(
        segments,
        Span::styled("  │  ", Style::default().fg(Color::DarkGray)),
        " ",
        max_width,
    )
}

fn render_header(frame: &mut Frame, lines: Vec<Line<'static>>, area: Rect) {
    let header = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray)),
        );
    frame.render_widget(header, area);
}

fn pack_segments(
    segments: Vec<Vec<Span<'static>>>,
    separator: Span<'static>,
    leading_pad: &str,
    max_width: usize,
) -> Vec<Line<'static>> {
    let max_width = max_width.max(1);
    let pad_width = Span::raw(leading_pad).width();
    let sep_width = separator.width();

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current_spans: Vec<Span<'static>> = Vec::new();
    let mut current_width: usize = 0;

    for seg in segments {
        let seg_width: usize = seg.iter().map(Span::width).sum();

        if current_spans.is_empty() {
            if pad_width > 0 {
                current_spans.push(Span::raw(leading_pad.to_string()));
                current_width = pad_width;
            }
            current_spans.extend(seg);
            current_width += seg_width;
        } else if current_width + sep_width + seg_width <= max_width {
            current_spans.push(separator.clone());
            current_spans.extend(seg);
            current_width += sep_width + seg_width;
        } else {
            lines.push(Line::from(std::mem::take(&mut current_spans)));
            if pad_width > 0 {
                current_spans.push(Span::raw(leading_pad.to_string()));
                current_width = pad_width;
            } else {
                current_width = 0;
            }
            current_spans.extend(seg);
            current_width += seg_width;
        }
    }

    if !current_spans.is_empty() {
        lines.push(Line::from(current_spans));
    }

    if lines.is_empty() {
        lines.push(Line::raw(""));
    }

    lines
}

fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> u16 {
    let max_w = (width as usize).max(1);
    let mut total: usize = 0;

    for line in lines {
        let line_w = line.width();
        if line_w <= max_w {
            total += 1;
            continue;
        }

        // Simulate word-wrapping (matching Ratatui's Wrap { trim: false })
        let full: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let mut cur_w = 0usize;
        let mut rows = 1usize;

        for token in full.split_inclusive(' ') {
            let tok_w = Span::raw(token).width();
            if cur_w == 0 {
                if tok_w <= max_w {
                    cur_w = tok_w;
                } else {
                    rows += (tok_w - 1) / max_w;
                    cur_w = ((tok_w - 1) % max_w) + 1;
                }
            } else if cur_w + tok_w <= max_w {
                cur_w += tok_w;
            } else {
                rows += 1;
                let trimmed_w = Span::raw(token.trim_start()).width();
                if trimmed_w <= max_w {
                    cur_w = trimmed_w;
                } else {
                    rows += (trimmed_w - 1) / max_w;
                    cur_w = ((trimmed_w - 1) % max_w) + 1;
                }
            }
        }
        total += rows;
    }

    (total.max(1)).min(u16::MAX as usize) as u16
}

fn render_main(frame: &mut Frame, app: &mut App, area: Rect) {
    match app.log_view {
        LogView::Hidden => {
            render_queue(frame, app, area);
        }
        LogView::Split => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
                .split(area);
            render_queue(frame, app, chunks[0]);
            render_log_pane(frame, app, chunks[1]);
        }
        LogView::Expanded => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(4), Constraint::Min(6)])
                .split(area);
            render_selected_summary_bar(frame, app, chunks[0]);
            render_log_pane(frame, app, chunks[1]);
        }
    }
}

fn render_queue(frame: &mut Frame, app: &mut App, area: Rect) {
    let title = format!(" Queue ({}) ", app.jobs.len());
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Blue));

    if app.jobs.is_empty() {
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let empty_lines = vec![
            Line::raw(""),
            Line::from(Span::styled(
                "Queue is empty",
                Style::default()
                    .fg(Color::Gray)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::raw(""),
            Line::from(vec![
                Span::raw("Paste links directly ("),
                Span::styled("Ctrl+Shift+V", Style::default().fg(Color::Cyan)),
                Span::raw(") or press "),
                Span::styled("a", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw(" to open the Add Links dialog."),
            ]),
            Line::from(vec![
                Span::raw("Adjust parallel downloads anytime with "),
                Span::styled("+", Style::default().fg(Color::Cyan)),
                Span::raw(" / "),
                Span::styled("-", Style::default().fg(Color::Cyan)),
                Span::raw("."),
            ]),
        ];

        let empty = Paragraph::new(empty_lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true });
        frame.render_widget(empty, inner);
        return;
    }

    let header = Row::new(vec![
        Cell::from("#"),
        Cell::from("Status"),
        Cell::from("Title / URL"),
        Cell::from("Progress"),
        Cell::from("Speed"),
        Cell::from("ETA"),
        Cell::from("Size"),
    ])
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
    .height(1);

    let rows: Vec<Row> = app.jobs.iter().map(job_to_row).collect();

    let widths = [
        Constraint::Length(4),
        Constraint::Length(12),
        Constraint::Min(24),
        Constraint::Length(22),
        Constraint::Length(12),
        Constraint::Length(9),
        Constraint::Length(11),
    ];

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    if app.jobs.is_empty() {
        app.table_state.select(None);
    } else {
        app.table_state
            .select(Some(app.selected.min(app.jobs.len() - 1)));
    }
    frame.render_stateful_widget(table, area, &mut app.table_state);
}

fn job_to_row(job: &Job) -> Row<'static> {
    let (status_color, progress_cell) = match &job.status {
        JobStatus::Queued => (Color::Yellow, "Waiting...".to_string()),
        JobStatus::Running => {
            let text = if let Some(phase) = &job.progress.phase {
                if phase.starts_with("Post-processing") {
                    phase.clone()
                } else if let Some(pct) = job.progress.percent {
                    render_inline_bar(pct)
                } else {
                    phase.clone()
                }
            } else if let Some(pct) = job.progress.percent {
                render_inline_bar(pct)
            } else {
                "Starting...".to_string()
            };
            (Color::Cyan, text)
        }
        JobStatus::Done => (Color::Green, render_inline_bar(100.0)),
        JobStatus::Failed(_) => {
            let text = if let Some(pct) = job.progress.percent {
                format!("Failed ({pct:.0}%)")
            } else {
                "Failed".to_string()
            };
            (Color::Red, text)
        }
        JobStatus::Cancelled => (Color::DarkGray, "Cancelled".to_string()),
    };

    let status_text = format!("{} {}", job.status.icon(), job.status.label());
    let speed = job.progress.speed.clone().unwrap_or_else(|| "-".to_string());
    let eta = job.progress.eta.clone().unwrap_or_else(|| "-".to_string());
    let size = job.progress.size.clone().unwrap_or_else(|| "-".to_string());

    Row::new(vec![
        Cell::from(format!("{}", job.id)).style(Style::default().fg(Color::DarkGray)),
        Cell::from(status_text).style(Style::default().fg(status_color)),
        Cell::from(job.display_name()),
        Cell::from(progress_cell).style(Style::default().fg(status_color)),
        Cell::from(speed),
        Cell::from(eta),
        Cell::from(size),
    ])
}

fn render_inline_bar(percent: f64) -> String {
    let clamped = percent.clamp(0.0, 100.0);
    const WIDTH: usize = 12;
    let filled = ((clamped / 100.0) * WIDTH as f64).round() as usize;
    let empty = WIDTH.saturating_sub(filled);
    format!(
        "[{}{}] {:5.1}%",
        "█".repeat(filled),
        "░".repeat(empty),
        clamped
    )
}

fn render_selected_summary_bar(frame: &mut Frame, app: &App, area: Rect) {
    let content = if let Some(job) = app.selected_job() {
        let elapsed = job
            .elapsed()
            .map(format_duration)
            .unwrap_or_else(|| "--:--".to_string());
        vec![
            Line::from(vec![
                Span::styled(
                    format!("#{} {} {} ", job.id, job.status.icon(), job.status.label()),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("│ Elapsed: {elapsed} │ ")),
                Span::styled(job.display_name(), Style::default().add_modifier(Modifier::BOLD)),
            ]),
            Line::from(vec![
                Span::styled("URL: ", Style::default().fg(Color::DarkGray)),
                Span::raw(job.url.clone()),
            ]),
        ]
    } else {
        vec![Line::from("No job selected")]
    };

    let p = Paragraph::new(content).block(
        Block::default()
            .title(" Selected Job (Expanded Logs — press 'l'/Esc to hide, Enter for split) ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan)),
    );
    frame.render_widget(p, area);
}

fn render_log_pane(frame: &mut Frame, app: &App, area: Rect) {
    let Some(job) = app.selected_job() else {
        let block = Block::default()
            .title(" Output Log ")
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray));
        let p = Paragraph::new("Select a job to view live yt-dlp output.")
            .style(Style::default().fg(Color::DarkGray))
            .block(block);
        frame.render_widget(p, area);
        return;
    };

    let elapsed = job
        .elapsed()
        .map(format_duration)
        .unwrap_or_else(|| "--:--".to_string());

    let scroll_tag = if app.log_scroll_from_bottom > 0 {
        format!(" ↑{} ", app.log_scroll_from_bottom)
    } else {
        " AUTO ".to_string()
    };

    let toggle_hint = match app.log_view {
        LogView::Expanded => "[l/Esc:hide Enter:split PgUp/Dn:scroll]",
        _ => "[l:hide Enter:expand PgUp/Dn:scroll]",
    };

    let title = format!(
        " Log #{} │ {} │ Elapsed {} │{}{toggle_hint} ",
        job.id,
        job.status.label(),
        elapsed,
        scroll_tag
    );

    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(Color::Gray).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line> = Vec::with_capacity(job.logs.len() + 3);
    lines.push(Line::from(vec![
        Span::styled("URL: ", Style::default().fg(Color::DarkGray)),
        Span::styled(job.url.clone(), Style::default().fg(Color::Blue)),
    ]));

    if let Some(dest) = &job.destination {
        lines.push(Line::from(vec![
            Span::styled("File: ", Style::default().fg(Color::DarkGray)),
            Span::styled(dest.clone(), Style::default().fg(Color::Green)),
        ]));
    }

    if let JobStatus::Failed(reason) = &job.status {
        lines.push(Line::from(vec![
            Span::styled(
                "Error: ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(reason.clone(), Style::default().fg(Color::Red)),
        ]));
    }

    for entry in &job.logs {
        let style = if entry.is_stderr {
            if entry.text.trim_start().starts_with("ERROR:") {
                Style::default().fg(Color::Red)
            } else {
                Style::default().fg(Color::Yellow)
            }
        } else {
            Style::default().fg(Color::Gray)
        };
        lines.push(Line::from(Span::styled(entry.text.clone(), style)));
    }

    let visible_height = inner.height as usize;
    let width = (inner.width as usize).max(1);
    let total_wrapped_lines: usize = lines
        .iter()
        .map(|l| {
            let w = l.width();
            if w == 0 { 1 } else { w.div_ceil(width) }
        })
        .sum();
    let max_offset = total_wrapped_lines.saturating_sub(visible_height);
    let offset = max_offset.saturating_sub(app.log_scroll_from_bottom);

    let paragraph = Paragraph::new(lines)
        .scroll((offset.min(u16::MAX as usize) as u16, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, inner);
}

struct FooterLayout {
    hint_lines: Vec<Line<'static>>,
    toast: Option<String>,
    toast_inline: bool,
    toast_rows: u16,
    height: u16,
}

fn footer_hint_items(mode: InputMode) -> Vec<&'static str> {
    match mode {
        InputMode::Normal => vec![
            "[a] Add/Paste",
            "[+/-] Workers",
            "[p] Pause",
            "[c] Cancel",
            "[r/R] Retry",
            "[d] Remove",
            "[C] Clear",
            "[o] Dir",
            "[l] Logs",
            "[?] Help",
            "[q] Quit",
        ],
        InputMode::AddLinks => vec![
            "[Paste/Type URLs]",
            "[Enter] Queue",
            "[Shift+Enter/Ctrl+J] Newline",
            "[Ctrl+U] Clear",
            "[Esc] Close",
        ],
        InputMode::EditOutputDir => vec!["[Enter] Save directory", "[Ctrl+U] Clear", "[Esc] Cancel"],
        InputMode::Help => vec!["Press Esc, ?, or Enter to close help"],
    }
}

fn build_footer_layout(app: &App, width: u16) -> FooterLayout {
    let items: Vec<Vec<Span<'static>>> = footer_hint_items(app.mode)
        .into_iter()
        .map(|item| vec![Span::styled(item, Style::default().fg(Color::DarkGray))])
        .collect();

    let hint_lines = pack_segments(items, Span::raw("  "), " ", width as usize);
    let hint_rows = wrapped_line_count(&hint_lines, width);

    let toast = app.active_toast().map(str::to_string);
    if let Some(ref toast_text) = toast {
        let toast_line = Line::from(Span::styled(
            format!(" {toast_text} "),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
        let single_line_width = if hint_rows == 1 {
            hint_lines.first().map(Line::width).unwrap_or(0)
        } else {
            usize::MAX
        };

        // Place toast inline on the right if hints fit on one line alongside it.
        if hint_rows == 1 && single_line_width + 2 + toast_line.width() <= width as usize {
            FooterLayout {
                hint_lines,
                toast,
                toast_inline: true,
                toast_rows: 1,
                height: 1,
            }
        } else {
            let toast_rows = wrapped_line_count(&[toast_line], width);
            FooterLayout {
                hint_lines,
                toast,
                toast_inline: false,
                toast_rows,
                height: hint_rows.saturating_add(toast_rows),
            }
        }
    } else {
        FooterLayout {
            hint_lines,
            toast: None,
            toast_inline: false,
            toast_rows: 0,
            height: hint_rows,
        }
    }
}

fn render_footer(frame: &mut Frame, layout: FooterLayout, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    if let Some(toast) = layout.toast {
        let toast_span = Span::styled(
            format!(" {toast} "),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );

        if layout.toast_inline && area.height == 1 {
            let toast_width = (toast_span.width() as u16).min(area.width);
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(toast_width)])
                .split(area);

            let left = Paragraph::new(layout.hint_lines).wrap(Wrap { trim: false });
            frame.render_widget(left, chunks[0]);

            let right = Paragraph::new(Line::from(toast_span)).alignment(Alignment::Right);
            frame.render_widget(right, chunks[1]);
        } else {
            let toast_h = layout.toast_rows.min(area.height);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(toast_h), Constraint::Min(0)])
                .split(area);

            let top = Paragraph::new(Line::from(toast_span)).wrap(Wrap { trim: false });
            frame.render_widget(top, chunks[0]);

            let bottom = Paragraph::new(layout.hint_lines).wrap(Wrap { trim: false });
            frame.render_widget(bottom, chunks[1]);
        }
    } else {
        let hints = Paragraph::new(layout.hint_lines).wrap(Wrap { trim: false });
        frame.render_widget(hints, area);
    }
}

fn render_add_links_modal(frame: &mut Frame, app: &App) {
    let area = centered_rect_min(76, 56, 60, 12, frame.area());
    frame.render_widget(Clear, area);

    let detected = extract_links(app.link_input.value()).len();
    let title = format!(" Add / Paste Links (detected: {detected}) ");
    let block = Block::default()
        .title(Span::styled(
            title,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // Instructions
            Constraint::Min(4),    // Input box
            Constraint::Length(2), // Notice / controls
        ])
        .split(inner);

    let instructions = Paragraph::new(
        "Paste one or many links (separated by newlines or spaces) and press Enter to queue.",
    )
    .style(Style::default().fg(Color::Gray))
    .wrap(Wrap { trim: true });
    frame.render_widget(instructions, layout[0]);

    let input_block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Blue))
        .title(" Links ");
    let input_inner = input_block.inner(layout[1]);

    // Render input text with inline cursor marker
    let text = app.link_input.value();
    let cursor_idx = app.link_input.cursor_char_index();
    let mut display_with_cursor = String::with_capacity(text.len() + 4);
    let mut inserted = false;
    for (i, ch) in text.chars().enumerate() {
        if i == cursor_idx {
            display_with_cursor.push('▏');
            inserted = true;
        }
        display_with_cursor.push(ch);
    }
    if !inserted {
        display_with_cursor.push('▏');
    }

    let line_count = display_with_cursor.lines().count();
    let scroll_y = line_count.saturating_sub(input_inner.height as usize);
    let input_widget = Paragraph::new(display_with_cursor)
        .block(input_block)
        .wrap(Wrap { trim: false })
        .scroll((scroll_y.min(u16::MAX as usize) as u16, 0));
    frame.render_widget(input_widget, layout[1]);

    let footer_line = if let Some(notice) = &app.link_modal_notice {
        Line::from(Span::styled(
            notice.clone(),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(vec![
            Span::styled("[Enter]", Style::default().fg(Color::Cyan)),
            Span::raw(" Queue  "),
            Span::styled("[Shift+Enter]", Style::default().fg(Color::Cyan)),
            Span::raw(" New line  "),
            Span::styled("[Ctrl+U]", Style::default().fg(Color::Cyan)),
            Span::raw(" Clear  "),
            Span::styled("[Esc]", Style::default().fg(Color::Cyan)),
            Span::raw(" Close"),
        ])
    };
    frame.render_widget(
        Paragraph::new(footer_line).wrap(Wrap { trim: true }),
        layout[2],
    );
}

fn render_output_dir_modal(frame: &mut Frame, app: &App) {
    let area = centered_rect_min(64, 52, 26, 7, frame.area());
    frame.render_widget(Clear, area);

    let block = Block::default()
        .title(Span::styled(
            " Output Directory (-P) ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new("Directory for newly started downloads (supports ~/):"),
        layout[0],
    );

    let val = app.dir_input.value();
    let cursor_idx = app.dir_input.cursor_char_index();
    let mut with_cursor = String::with_capacity(val.len() + 4);
    let mut placed = false;
    for (i, ch) in val.chars().enumerate() {
        if i == cursor_idx {
            with_cursor.push('▏');
            placed = true;
        }
        with_cursor.push(ch);
    }
    if !placed {
        with_cursor.push('▏');
    }

    let box_widget = Paragraph::new(with_cursor).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Blue)),
    );
    frame.render_widget(box_widget, layout[1]);

    frame.render_widget(
        Paragraph::new("[Enter] Save   [Esc] Cancel").style(Style::default().fg(Color::DarkGray)),
        layout[2],
    );
}

fn render_help_modal(frame: &mut Frame) {
    let area = centered_rect_min(68, 60, 74, 20, frame.area());
    frame.render_widget(Clear, area);

    let block = Block::default()
        .title(Span::styled(
            " ytqueue Keybindings ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let rows = vec![
        ("Paste (Ctrl+Shift+V)", "Immediately queue pasted URL(s) from anywhere"),
        ("a / i", "Open Add/Paste Links dialog (supports multi-line paste)"),
        ("+ / = / ]", "Increase parallel yt-dlp instances (up to 32)"),
        ("- / [", "Decrease parallel yt-dlp instances (down to 1)"),
        ("p / Space", "Pause / resume dispatching queued downloads"),
        ("j / k / ↑ / ↓", "Move selection down / up"),
        ("g / G", "Jump to first / last job"),
        ("J / K / Shift+↑/↓", "Move selected job down / up in queue order"),
        ("c", "Cancel selected running or queued job"),
        ("r", "Retry selected failed or cancelled job"),
        ("R", "Retry all failed and cancelled jobs"),
        ("d / Delete", "Remove selected non-running job"),
        ("C", "Clear all completed and cancelled jobs"),
        ("o", "Change output directory for new downloads"),
        ("l", "Toggle bottom output log panel"),
        ("Enter", "Toggle full-height output log view"),
        ("PgUp / PgDn", "Scroll selected job's log output"),
        ("? / h", "Toggle this help dialog"),
        ("q / Ctrl+C", "Quit (cleanly stops active yt-dlp processes)"),
    ];

    let table_rows: Vec<Row> = rows
        .into_iter()
        .map(|(k, desc)| {
            Row::new(vec![
                Cell::from(k).style(
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(desc),
            ])
        })
        .collect();

    let table = Table::new(
        table_rows,
        [Constraint::Length(22), Constraint::Min(30)],
    )
    .block(block);
    frame.render_widget(table, area);
}

fn centered_rect_min(
    percent_x: u16,
    min_w: u16,
    percent_y: u16,
    min_h: u16,
    r: Rect,
) -> Rect {
    let target_w = ((r.width as u32 * percent_x as u32) / 100) as u16;
    let target_h = ((r.height as u32 * percent_y as u32) / 100) as u16;
    let w = target_w.max(min_w).min(r.width);
    let h = target_h.max(min_h).min(r.height);
    let x = r.x + r.width.saturating_sub(w) / 2;
    let y = r.y + r.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}
