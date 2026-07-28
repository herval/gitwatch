use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};

use crate::app::{App, Screen};
use crate::diff::{DiffLine, DisplayLine, layout_diff, parse_unified_diff};
use crate::git::{DiffStat, FileChange};

const ACCENT: Color = Color::Blue;
const HEADER_BG: Color = Color::DarkGray;
const HEADER_FG: Color = Color::White;
const MUTED: Color = Color::DarkGray;

pub fn draw(frame: &mut Frame<'_>, app: &mut App) {
    if frame.area().width < 48 || frame.area().height < 8 {
        frame.render_widget(
            Paragraph::new("gitwatch needs a terminal at least 48×8").alignment(Alignment::Center),
            frame.area(),
        );
        return;
    }

    match app.screen {
        Screen::Diff(_) => draw_diff(frame, app),
        _ => {
            draw_list(frame, app);
            match app.screen {
                Screen::Help => draw_help(frame),
                Screen::Commit(_) => draw_commit(frame, app),
                Screen::ConfirmDiscard(_) => draw_discard(frame, app),
                _ => {}
            }
        }
    }
}

fn draw_list(frame: &mut Frame<'_>, app: &App) {
    let area = frame.area();
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .areas(area);

    let root = app
        .repo
        .root()
        .file_name()
        .unwrap_or_else(|| app.repo.root().as_os_str())
        .to_string_lossy();
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    " gitwatch ",
                    Style::default()
                        .fg(HEADER_FG)
                        .bg(HEADER_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(root, Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(format!("  {}", app.branch), Style::default().fg(MUTED)),
            ]),
            summary_line(app),
        ]),
        header,
    );

    if app.changes.is_empty() {
        let (text, color) = empty_state(app);
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::default().fg(color))
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: false }),
            vertically_centered(body, 2),
        );
    } else {
        let rows = app.changes.iter().map(change_row);
        let table = Table::new(
            rows,
            [
                Constraint::Length(3),
                Constraint::Fill(1),
                Constraint::Length(14),
                Constraint::Length(20),
            ],
        )
        .column_spacing(1)
        .row_highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("› ");
        let mut state = TableState::default().with_selected(Some(app.selected));
        frame.render_stateful_widget(table, body, &mut state);
    }

    let mut spans = vec![key("Enter"), label(" diff   ")];
    if app.is_branch_mode() {
        spans.extend([
            key("a"),
            label(" working tree   "),
            key("r"),
            label(" refresh   "),
        ]);
    } else {
        spans.extend([
            key("s"),
            label(" stage   "),
            key("u"),
            label(" unstage   "),
            key("S"),
            label(" stage all   "),
            key("U"),
            label(" unstage all   "),
            key("d"),
            label(" discard   "),
            key("c"),
            label(" commit   "),
            key("a"),
            label(" all changes   "),
        ]);
    }
    spans.extend([key("?"), label(" help   "), key("q"), label(" quit")]);
    let help = Line::from(spans);
    let message = if let Some(notice) = &app.notice {
        Line::styled(
            format!("{} {}", if notice.error { "!" } else { "✓" }, notice.text),
            Style::default().fg(if notice.error {
                Color::Red
            } else {
                Color::Green
            }),
        )
    } else {
        Line::styled(
            "auto-refreshing · r refresh now",
            Style::default().fg(MUTED),
        )
    };
    frame.render_widget(Paragraph::new(vec![help, message]), footer);
}

/// The second header line: what the list is showing, and against what.
fn summary_line(app: &App) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            if app.is_branch_mode() {
                "All changes"
            } else {
                "Changes"
            },
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", app.changes.len()),
            Style::default().fg(MUTED),
        ),
    ];
    if let Some(base) = app.base.as_ref().filter(|_| app.is_branch_mode()) {
        spans.push(Span::styled(
            format!("  ·  vs {} ({})", base.label, base.short),
            Style::default().fg(ACCENT),
        ));
    }
    Line::from(spans)
}

fn empty_state(app: &App) -> (String, Color) {
    if let Some(error) = &app.base_error {
        return (error.clone(), Color::Red);
    }
    match app.base.as_ref().filter(|_| app.is_branch_mode()) {
        Some(base) => (format!("No changes compared to {}", base.label), MUTED),
        None => ("Working tree clean — watching for changes".into(), MUTED),
    }
}

fn change_row(change: &FileChange) -> Row<'static> {
    let status_color = if change.is_untracked() {
        MUTED
    } else if change.is_branch() {
        match change.index_status {
            'A' => Color::Green,
            'D' => Color::Red,
            'R' | 'C' => Color::Cyan,
            _ => Color::Blue,
        }
    } else if change.is_conflicted() {
        Color::Red
    } else if change.is_staged() {
        Color::Green
    } else {
        Color::Blue
    };
    Row::new(vec![
        Cell::from(change.status_code()).style(
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from(change.display_path()),
        Cell::from(format_stat(change.stat.as_ref())),
        Cell::from(change.state_label()).style(Style::default().fg(MUTED)),
    ])
}

fn format_stat(stat: Option<&DiffStat>) -> Line<'static> {
    match stat {
        Some(stat) if stat.binary => Line::styled("binary", Style::default().fg(MUTED)),
        Some(stat) => Line::from(vec![
            Span::styled(
                format!("+{}", stat.insertions),
                Style::default().fg(Color::Green),
            ),
            Span::raw(" "),
            Span::styled(
                format!("-{}", stat.deletions),
                Style::default().fg(Color::Red),
            ),
        ]),
        None => Line::default(),
    }
}

fn draw_diff(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);

    let notice = app
        .notice
        .as_ref()
        .map(|notice| (notice.text.clone(), notice.error));
    let base_label = app
        .base
        .as_ref()
        .filter(|_| app.is_branch_mode())
        .map(|base| format!("  vs {}", base.label));
    let Screen::Diff(diff) = &mut app.screen else {
        return;
    };
    let numbered_lines = parse_unified_diff(&diff.text);
    let number_width = numbered_lines
        .iter()
        .flat_map(|line| [line.old_line, line.new_line])
        .flatten()
        .max()
        .unwrap_or(0)
        .to_string()
        .len()
        .max(2);
    let [gutter, content] = Layout::horizontal([
        Constraint::Length((number_width * 2 + 3) as u16),
        Constraint::Min(1),
    ])
    .areas(body);
    diff.viewport_height = body.height.max(1);
    diff.set_content_width(content.width);
    let displayed_lines = layout_diff(&numbered_lines, diff.content_width as usize, diff.wrap);
    let max_scroll = displayed_lines
        .len()
        .saturating_sub(diff.viewport_height as usize);
    diff.vertical = diff.vertical.min(max_scroll.min(u16::MAX as usize) as u16);

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(vec![
                Span::styled(
                    " Unified diff ",
                    Style::default()
                        .fg(HEADER_FG)
                        .bg(HEADER_BG)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(
                    diff.title.clone(),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(base_label.unwrap_or_default(), Style::default().fg(ACCENT)),
            ]),
            source_location(
                &displayed_lines,
                diff.vertical as usize,
                diff.viewport_height as usize,
            ),
        ]),
        header,
    );
    frame.render_widget(
        Paragraph::new(diff_gutter(&displayed_lines, number_width)).scroll((diff.vertical, 0)),
        gutter,
    );
    frame.render_widget(
        Paragraph::new(diff_text(
            &displayed_lines,
            &numbered_lines,
            diff.search_query.as_deref(),
        ))
        .scroll((diff.vertical, if diff.wrap { 0 } else { diff.horizontal })),
        content,
    );
    if let Some(input) = &diff.search_input {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                key("/"),
                Span::raw(input.clone()),
                label("  Enter search · Esc cancel"),
            ])),
            footer,
        );
        frame.set_cursor_position(Position::new(
            footer.x + 1 + input.len().min(footer.width.saturating_sub(2) as usize) as u16,
            footer.y,
        ));
    } else if let Some(input) = &diff.goto_line {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                key(":"),
                Span::raw(input.clone()),
                label("  Enter go to source line · Esc cancel"),
            ])),
            footer,
        );
        frame.set_cursor_position(Position::new(
            footer.x + 1 + input.len().min(footer.width.saturating_sub(2) as usize) as u16,
            footer.y,
        ));
    } else {
        let footer_line = if let Some((message, error)) = notice {
            Line::styled(
                format!("{} {message}", if error { "!" } else { "✓" }),
                Style::default().fg(if error { Color::Red } else { Color::Green }),
            )
        } else {
            let mut spans = vec![key("j/k"), label(" scroll   ")];
            if !diff.wrap {
                spans.extend([key("h/l"), label(" horizontal   ")]);
            }
            spans.extend([
                key("PgUp/PgDn"),
                label(" page   "),
                key("g/G"),
                label(" ends   "),
                key("n/p"),
                label(" file   "),
                key(":"),
                label(" line   "),
                key("/"),
                label(" search   "),
                key("w"),
                label(if diff.wrap {
                    " wrap:on   "
                } else {
                    " wrap:off   "
                }),
                key("r"),
                label(" refresh   "),
                key("Esc"),
                label(" back"),
            ]);
            Line::from(spans)
        };
        frame.render_widget(Paragraph::new(footer_line), footer);
    }
}

fn source_location(lines: &[DisplayLine], start: usize, height: usize) -> Line<'static> {
    let source = lines
        .iter()
        .skip(start)
        .take(height.max(1))
        .find(|line| line.old_line.is_some() || line.new_line.is_some());
    let location = match source {
        Some(line) => match (line.old_line, line.new_line) {
            (Some(old), Some(new)) => format!("old {old} · new {new}"),
            (Some(old), None) => format!("old {old}"),
            (None, Some(new)) => format!("new {new}"),
            (None, None) => unreachable!(),
        },
        None => "no source lines in view".into(),
    };
    Line::styled(location, Style::default().fg(MUTED))
}

fn diff_gutter(lines: &[DisplayLine], width: usize) -> Text<'static> {
    Text::from(
        lines
            .iter()
            .map(|line| {
                let displayed_old = (!line.continuation).then_some(line.old_line).flatten();
                let displayed_new = (!line.continuation).then_some(line.new_line).flatten();
                let old = displayed_old
                    .map(|number| format!("{number:>width$}"))
                    .unwrap_or_else(|| " ".repeat(width));
                let new = displayed_new
                    .map(|number| format!("{number:>width$}"))
                    .unwrap_or_else(|| " ".repeat(width));
                let old_color = if displayed_old.is_some() && displayed_new.is_none() {
                    Color::Red
                } else {
                    MUTED
                };
                let new_color = if displayed_new.is_some() && displayed_old.is_none() {
                    Color::Green
                } else {
                    MUTED
                };
                Line::from(vec![
                    Span::styled(old, Style::default().fg(old_color)),
                    Span::raw(" "),
                    Span::styled(new, Style::default().fg(new_color)),
                    Span::styled(" │", Style::default().fg(MUTED)),
                ])
            })
            .collect::<Vec<_>>(),
    )
}

fn diff_text(
    displayed: &[DisplayLine],
    logical: &[DiffLine],
    query: Option<&str>,
) -> Text<'static> {
    Text::from(
        displayed
            .iter()
            .map(|line| {
                let source = &logical[line.logical_index].text;
                let style = if source.starts_with("──") {
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else if source.starts_with("@@") {
                    Style::default().fg(Color::Cyan)
                } else if source.starts_with("+++") || source.starts_with("---") {
                    Style::default()
                        .fg(Color::Blue)
                        .add_modifier(Modifier::BOLD)
                } else if source.starts_with('+') {
                    Style::default().fg(Color::Green)
                } else if source.starts_with('-') {
                    Style::default().fg(Color::Red)
                } else if source.starts_with("diff ") || source.starts_with("index ") {
                    Style::default().fg(MUTED)
                } else {
                    Style::default()
                };
                highlighted_line(&line.text, style, query)
            })
            .collect::<Vec<_>>(),
    )
}

fn highlighted_line(line: &str, style: Style, query: Option<&str>) -> Line<'static> {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return Line::styled(line.to_owned(), style);
    };
    let mut spans = Vec::new();
    let mut end = 0;
    for (start, matched) in line.match_indices(query) {
        if start > end {
            spans.push(Span::styled(line[end..start].to_owned(), style));
        }
        spans.push(Span::styled(
            matched.to_owned(),
            style
                .fg(Color::White)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ));
        end = start + matched.len();
    }
    if spans.is_empty() {
        return Line::styled(line.to_owned(), style);
    }
    if end < line.len() {
        spans.push(Span::styled(line[end..].to_owned(), style));
    }
    Line::from(spans)
}

fn draw_help(frame: &mut Frame<'_>) {
    let area = centered_rect(frame.area(), 66, 22);
    frame.render_widget(Clear, area);
    let text = vec![
        Line::styled(
            "gitwatch keys",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
        help_line("↑/↓, j/k", "select a changed path"),
        help_line("Enter", "view its staged and unstaged patches"),
        help_line("a", "toggle every change on this branch since it forked"),
        help_line("s / u", "stage or unstage the selected path"),
        help_line("S / U", "stage or unstage all paths"),
        help_line("d", "discard unstaged changes in the selected path"),
        help_line("c", "commit staged changes"),
        help_line("r", "refresh immediately"),
        help_line("?", "show or close this help"),
        help_line("q", "quit"),
        Line::raw(""),
        Line::styled(
            "Staging, discarding and committing are unavailable while showing all changes.",
            Style::default().fg(MUTED),
        ),
        Line::styled("Esc, ? or q closes help", Style::default().fg(MUTED)),
    ];
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(ACCENT))
                    .title(" Help "),
            )
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_commit(frame: &mut Frame<'_>, app: &App) {
    let area = centered_rect(frame.area(), 70, 7);
    frame.render_widget(Clear, area);
    let Screen::Commit(message) = &app.screen else {
        return;
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .title(" Commit staged changes ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [prompt, hint] =
        Layout::vertical([Constraint::Length(3), Constraint::Length(1)]).areas(inner);
    frame.render_widget(
        Paragraph::new(message.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(MUTED)),
        ),
        prompt,
    );
    let hint_line = if let Some(notice) = &app.notice {
        Line::styled(
            format!("{} {}", if notice.error { "!" } else { "✓" }, notice.text),
            Style::default().fg(if notice.error {
                Color::Red
            } else {
                Color::Green
            }),
        )
    } else {
        Line::styled(
            "Enter commit · Esc cancel · Ctrl+W delete word",
            Style::default().fg(MUTED),
        )
    };
    frame.render_widget(Paragraph::new(hint_line), hint);
    let cursor_offset = message
        .chars()
        .count()
        .min(prompt.width.saturating_sub(3) as usize) as u16;
    frame.set_cursor_position(Position::new(prompt.x + 1 + cursor_offset, prompt.y + 1));
}

fn draw_discard(frame: &mut Frame<'_>, app: &App) {
    let area = centered_rect(frame.area(), 72, 7);
    frame.render_widget(Clear, area);
    let Screen::ConfirmDiscard(change) = &app.screen else {
        return;
    };
    let action = if change.is_untracked() {
        format!("Permanently delete untracked {}?", change.display_path())
    } else {
        format!("Discard unstaged changes in {}?", change.display_path())
    };
    let warning = if change.is_untracked() {
        "This file is not recoverable through Git."
    } else {
        "Staged changes are preserved. Discarded worktree edits are not."
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(action, Style::default().add_modifier(Modifier::BOLD)),
            Line::raw(""),
            Line::styled(warning, Style::default().fg(Color::Red)),
            Line::raw(""),
            Line::from(vec![
                key("y/Enter"),
                label(" confirm   "),
                key("n/Esc"),
                label(" cancel"),
            ]),
        ])
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red))
                .title(" Discard changes "),
        )
        .wrap(Wrap { trim: false }),
        area,
    );
}

fn help_line<'a>(shortcut: &'a str, description: &'a str) -> Line<'a> {
    Line::from(vec![
        Span::styled(
            format!("{shortcut:<12}"),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::raw(description),
    ])
}

fn key(value: &str) -> Span<'_> {
    Span::styled(
        value,
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
    )
}

fn label(value: &str) -> Span<'_> {
    Span::styled(value, Style::default().fg(MUTED))
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let [vertical] = Layout::vertical([Constraint::Length(
        height.min(area.height.saturating_sub(2)),
    )])
    .flex(Flex::Center)
    .areas(area);
    let [horizontal] =
        Layout::horizontal([Constraint::Length(width.min(area.width.saturating_sub(2)))])
            .flex(Flex::Center)
            .areas(vertical);
    horizontal
}

fn vertically_centered(area: Rect, height: u16) -> Rect {
    let [centered] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    centered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{DiffStat, Repo};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    #[test]
    fn renders_change_list_and_footer() {
        let change = FileChange {
            path: PathBuf::from("src/main.rs"),
            original_path: None,
            index_status: 'M',
            worktree_status: ' ',
            stat: Some(DiffStat {
                insertions: 3,
                deletions: 1,
                binary: false,
            }),
            source: crate::git::ChangeSource::Worktree,
        };
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![change]);
        let rendered = render(&mut app, 100, 12);
        assert!(rendered.contains("src/main.rs"));
        assert!(rendered.contains("+3 -1"));
        assert!(rendered.contains("commit"));
    }

    #[test]
    fn branch_mode_names_the_base_and_hides_staging_keys() {
        let change = FileChange {
            path: PathBuf::from("src/main.rs"),
            original_path: None,
            index_status: 'A',
            worktree_status: ' ',
            stat: None,
            source: crate::git::ChangeSource::Branch,
        };
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![change]);
        app.mode = crate::app::ViewMode::Branch;
        app.base = Some(crate::git::BranchBase {
            label: "origin/main".into(),
            commit: "a1b2c3d4e5f6".into(),
            short: "a1b2c3d".into(),
        });

        let rendered = render(&mut app, 100, 12);
        assert!(rendered.contains("All changes"));
        assert!(rendered.contains("vs origin/main (a1b2c3d)"));
        assert!(rendered.contains("added"));
        assert!(rendered.contains("working tree"));
        assert!(!rendered.contains("stage"), "{rendered}");
        assert!(!rendered.contains("commit"), "{rendered}");
    }

    #[test]
    fn branch_mode_empty_state_names_the_base() {
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![]);
        app.mode = crate::app::ViewMode::Branch;
        app.base = Some(crate::git::BranchBase {
            label: "origin/main".into(),
            commit: "a1b2c3d4e5f6".into(),
            short: "a1b2c3d".into(),
        });
        assert!(render(&mut app, 80, 10).contains("No changes compared to origin/main"));

        app.base = None;
        app.base_error = Some("origin/nope is not a ref in this repository".into());
        assert!(render(&mut app, 80, 10).contains("is not a ref"));
    }

    #[test]
    fn renders_clean_state() {
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![]);
        let rendered = render(&mut app, 80, 10);
        assert!(rendered.contains("Working tree clean"));
    }

    #[test]
    fn diff_footer_shows_file_navigation() {
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![]);
        app.screen = Screen::Diff(crate::app::DiffView {
            path: PathBuf::from("src/main.rs"),
            title: "src/main.rs".into(),
            text: "@@ -1 +1 @@\n-old\n+new".into(),
            vertical: 0,
            horizontal: 0,
            viewport_height: 1,
            goto_line: None,
            search_input: None,
            search_query: None,
            wrap: true,
            content_width: 80,
        });
        let rendered = render(&mut app, 100, 12);
        assert!(rendered.contains("n/p"));
        assert!(rendered.contains("file"));
    }

    #[test]
    fn wrapping_tracks_the_live_diff_pane_width() {
        let mut app = App::test(Repo::at(PathBuf::from("/tmp/project")), vec![]);
        app.screen = Screen::Diff(crate::app::DiffView {
            path: PathBuf::from("src/main.rs"),
            title: "src/main.rs".into(),
            text: format!("@@ -1 +1 @@\n-{}\n+{}", "a".repeat(150), "b".repeat(150)),
            vertical: 0,
            horizontal: 0,
            viewport_height: 1,
            goto_line: None,
            search_input: None,
            search_query: None,
            wrap: true,
            content_width: 80,
        });

        render(&mut app, 60, 12);
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert_eq!(diff.content_width, 53);
        let narrow_line_count = diff.line_count();

        render(&mut app, 100, 12);
        let Screen::Diff(diff) = &app.screen else {
            panic!("expected diff screen");
        };
        assert_eq!(diff.content_width, 93);
        assert!(diff.line_count() < narrow_line_count);
    }

    fn render(app: &mut App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let mut output = String::new();
        for y in 0..height {
            for x in 0..width {
                output.push_str(buffer.cell((x, y)).unwrap().symbol());
            }
            output.push('\n');
        }
        output
    }
}
