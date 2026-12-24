//! Interactive typed comparison with explicit, one-shot apply/save confirmation.

use crate::{
    Result,
    compare::{ComparisonRow, Field, Status},
    comparison_snapshot, preview,
    write::{Direction, Plan},
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Cell, List, ListState, Paragraph, Row, Table, TableState, Wrap},
};
use std::{
    env,
    io::{self, IsTerminal},
    path::{self, Path},
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread::{self, JoinHandle},
    time::Duration,
};

const MIN_WIDTH: u16 = 32;
const MIN_HEIGHT: u16 = 5;

type Snapshot = std::result::Result<Vec<ComparisonRow>, String>;

#[derive(PartialEq, Eq)]
enum Action {
    None,
    Refresh,
    Edit,
    SelectNode,
    Prepare(Direction),
    Execute,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Refresh,
    RefreshAfterWrite,
    Prepare(Direction),
    Execute,
}

struct Preview {
    plan: Plan,
    scroll: PanelScroll,
}

enum ReadOnlyPanel {
    Help(PanelScroll),
    Detail { row: usize, scroll: PanelScroll },
}

impl ReadOnlyPanel {
    fn scroll_mut(&mut self) -> &mut PanelScroll {
        match self {
            Self::Help(scroll) | Self::Detail { scroll, .. } => scroll,
        }
    }
}

#[derive(Default)]
struct PanelScroll {
    offset: u16,
    max: u16,
}

impl PanelScroll {
    fn fit(&mut self, total: usize, height: u16) {
        // The plan is bounded to 32 KiB before display.
        self.max = u16::try_from(total.saturating_sub(usize::from(height))).unwrap_or(u16::MAX);
        self.offset = self.offset.min(self.max);
    }

    fn down(&mut self) {
        self.offset = self.offset.saturating_add(1).min(self.max);
    }

    fn up(&mut self) {
        self.offset = self.offset.saturating_sub(1);
    }
}

const FILE_COLOR: Color = Color::LightBlue;
const LIVE_COLOR: Color = Color::Magenta;

fn status_marker(status: Status) -> (&'static str, Style) {
    let (symbol, color) = match status {
        Status::Same => ("=", Color::Reset),
        Status::Different => ("*", Color::Yellow),
        Status::TypeMismatch => ("!", Color::Red),
        Status::FileOnly => ("↑", FILE_COLOR),
        Status::LiveOnly => ("↓", LIVE_COLOR),
    };
    (
        symbol,
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )
}

fn quit_key(key: KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
        && (key.code == KeyCode::Char('q')
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)))
}

fn confirmation_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers == KeyModifiers::NONE
        && matches!(key.code, KeyCode::Char('y') | KeyCode::Enter)
}

fn direction_style(direction: Direction) -> Style {
    Style::default()
        .fg(match direction {
            Direction::Apply => LIVE_COLOR,
            Direction::Save => FILE_COLOR,
        })
        .add_modifier(Modifier::BOLD)
}

fn padded_title(mut title: Line<'static>) -> Line<'static> {
    title.spans.insert(0, Span::raw("─"));
    title
}

fn bottom_position(label: String) -> Line<'static> {
    Line::from(vec![Span::raw(label), Span::raw("─")]).right_aligned()
}

fn direction_heading(direction: Direction, compact: bool, count: usize) -> Line<'static> {
    let (action, arrow) = match direction {
        Direction::Apply => ("Apply", " -> "),
        Direction::Save => ("Save", " <- "),
    };
    let (file, live) = if compact {
        ("File", "Live")
    } else {
        ("File YAML", "Live ROS")
    };
    let count = if compact {
        format!(" ({count})")
    } else {
        format!(" | {count} parameter(s)")
    };
    Line::from(vec![
        Span::styled(format!("CONFIRM {action}: "), direction_style(direction)),
        Span::styled(file, Style::default().fg(FILE_COLOR)),
        Span::raw(if compact { arrow.trim() } else { arrow }),
        Span::styled(live, Style::default().fg(LIVE_COLOR)),
        Span::raw(count),
    ])
}

fn confirmation_controls(width: u16) -> Line<'static> {
    let (confirm, cancel, scroll) = if width < 54 {
        ("Enter/y:write", " Esc:no", " j/k:scroll")
    } else {
        (
            "Enter/y: confirm write",
            " | n/Esc: cancel",
            " | j/k: scroll",
        )
    };
    let mut spans = vec![
        Span::styled(
            confirm,
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(cancel),
    ];
    if confirm.len() + cancel.len() + scroll.len() <= usize::from(width) {
        spans.push(Span::raw(scroll));
    }
    Line::from(spans)
}

fn value(field: Option<&Field>) -> &str {
    field.map_or("-", |field| field.value.as_str())
}

fn kind(field: Option<&Field>) -> &str {
    field.map_or("-", |field| field.kind)
}

fn types(entry: &ComparisonRow) -> String {
    let file = kind(entry.file.as_ref());
    let live = kind(entry.live.as_ref());
    if file == live || entry.live.is_none() {
        file.into()
    } else if entry.file.is_none() {
        live.into()
    } else {
        format!("{file} / {live}")
    }
}

fn compact_kind(kind: &str) -> &str {
    match kind {
        "integer" => "int",
        "integer_array" => "int[]",
        "double_array" => "f64[]",
        "string" => "str",
        "string_array" => "str[]",
        "bool_array" => "bool[]",
        "byte_array" => "byte[]",
        other => other,
    }
}

fn compact_types(entry: &ComparisonRow) -> String {
    let file = compact_kind(kind(entry.file.as_ref()));
    let live = compact_kind(kind(entry.live.as_ref()));
    if file == live || entry.live.is_none() {
        file.into()
    } else if entry.file.is_none() {
        live.into()
    } else {
        format!("{file}/{live}")
    }
}

fn shortcut_line(width: u16, differences_only: bool) -> Line<'static> {
    let wide = width >= 70;
    let separator = if wide { " | " } else { " " };
    let filter = if differences_only {
        "d: Diff"
    } else {
        "d: All"
    };
    let items = [
        ("a: apply", direction_style(Direction::Apply)),
        ("s: save", direction_style(Direction::Save)),
        (filter, Style::default()),
        (if wide { "r: refresh" } else { "r" }, Style::default()),
        (if wide { "q: quit" } else { "q" }, Style::default()),
        (if wide { "?: help" } else { "?" }, Style::default()),
        (if wide { "Tab: node" } else { "Tab" }, Style::default()),
        (if wide { "e: edit" } else { "e" }, Style::default()),
        ("Enter: detail", Style::default()),
        ("j/k: select", Style::default()),
    ];
    let items = if wide {
        &items[..]
    } else {
        &items[..items.len() - 4]
    };
    let mut spans = Vec::new();
    let mut used = 0;
    for (index, &(label, style)) in items.iter().enumerate() {
        let prefix = if index == 0 { "" } else { separator };
        let reserve = if index + 1 < items.len() { 4 } else { 0 };
        if used + prefix.len() + label.len() + reserve > usize::from(width) {
            spans.push(Span::raw(" ..."));
            break;
        }
        spans.push(Span::raw(prefix));
        spans.push(Span::styled(label, style));
        used += prefix.len() + label.len();
    }
    Line::from(spans)
}

fn preview_text(description: &str) -> Text<'_> {
    Text::from(
        description
            .lines()
            .map(|line| {
                let style = if line.starts_with("  Before:") {
                    Style::default().fg(Color::Yellow)
                } else if line.starts_with("  After:") {
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD)
                } else if line.starts_with("File:") {
                    Style::default().fg(FILE_COLOR)
                } else if line.starts_with("Node:") {
                    Style::default().fg(LIVE_COLOR)
                } else if line.starts_with('"') {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::styled(line, style)
            })
            .collect::<Vec<_>>(),
    )
}

struct App {
    rows: Vec<ComparisonRow>,
    differences_only: bool,
    selection: TableState,
    has_snapshot: bool,
    busy: Option<Job>,
    preview: Option<Preview>,
    panel: Option<ReadOnlyPanel>,
    error: Option<String>,
    notice: Option<String>,
    must_refresh: bool,
    can_confirm: bool,
    show_target: bool,
}

impl App {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            differences_only: false,
            selection: TableState::default(),
            has_snapshot: false,
            busy: None,
            preview: None,
            panel: None,
            error: None,
            notice: None,
            must_refresh: false,
            can_confirm: false,
            show_target: false,
        }
    }

    fn entries(&self) -> Vec<&ComparisonRow> {
        self.rows
            .iter()
            .filter(|row| !self.differences_only || row.status != Status::Same)
            .collect()
    }

    fn selected_name(&self) -> Option<String> {
        self.selection
            .selected()
            .and_then(|index| self.entries().get(index).map(|row| row.name.clone()))
    }

    fn select_name(&mut self, name: Option<String>) {
        let entries = self.entries();
        let selected = name
            .and_then(|name| entries.iter().position(|row| row.name == name))
            .or_else(|| (!entries.is_empty()).then_some(0));
        self.selection.select(selected);
    }

    fn toggle_filter(&mut self) {
        let selected = self.selected_name();
        self.differences_only = !self.differences_only;
        self.select_name(selected);
    }

    fn begin_refresh(&mut self) {
        self.busy = Some(Job::Refresh);
        self.error = None;
        self.notice = None;
    }

    fn finish_refresh(&mut self, result: Snapshot) {
        self.busy = None;
        match result {
            Ok(rows) => {
                let selected = self.selected_name();
                self.rows = rows;
                self.has_snapshot = true;
                self.error = None;
                self.must_refresh = false;
                self.select_name(selected);
            }
            Err(error) => {
                self.error = Some(error);
                self.must_refresh = true;
            }
        }
    }

    fn finish_prepare(&mut self, result: std::result::Result<(Plan, Vec<ComparisonRow>), String>) {
        self.busy = None;
        match result {
            Ok((plan, rows)) => {
                self.finish_refresh(Ok(rows));
                if plan.count() == 0 {
                    self.notice = Some("No changes; no write".into());
                } else {
                    self.preview = Some(Preview {
                        plan,
                        scroll: PanelScroll::default(),
                    });
                    self.can_confirm = false;
                }
            }
            Err(error) => {
                self.error = Some(format!("Plan rejected; no write: {error}"));
                self.must_refresh = true;
            }
        }
    }

    fn finish_execute(&mut self, result: std::result::Result<String, String>) {
        self.busy = None;
        self.must_refresh = true;
        match result {
            Ok(message) => self.notice = Some(message),
            Err(error) => self.error = Some(format!("{error}; r: refresh")),
        }
    }

    fn state_label(&self) -> String {
        match self.busy {
            Some(Job::Refresh) => {
                return if self.has_snapshot {
                    "Refreshing (previous snapshot shown)"
                } else {
                    "Refreshing..."
                }
                .into();
            }
            Some(Job::RefreshAfterWrite) => {
                return format!(
                    "Refreshing after write\n{}",
                    self.notice.as_deref().unwrap_or("write complete")
                );
            }
            Some(Job::Prepare(direction)) => {
                return format!("Preparing {} (read-only)", direction.label());
            }
            Some(Job::Execute) => {
                return "Write in progress; wait for result (cannot cancel)".into();
            }
            None => {}
        }
        if let Some(error) = &self.error {
            let state = if self.has_snapshot {
                "Error (stale snapshot)"
            } else {
                "Error (no snapshot)"
            };
            // Never pass control characters originating from a remote error to a terminal.
            return format!(
                "{state}: {}{}",
                error.escape_debug(),
                self.notice.as_ref().map_or(String::new(), |notice| format!(
                    "\n{}",
                    notice.escape_debug()
                ))
            );
        }
        if let Some(notice) = &self.notice {
            return notice.escape_debug().to_string();
        }
        if self.has_snapshot {
            String::new()
        } else {
            "No snapshot".into()
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if key.kind != KeyEventKind::Press && key.kind != KeyEventKind::Repeat {
            return Action::None;
        }
        if self.busy == Some(Job::Execute) {
            // Once confirmed, a write might already have reached the target.
            // Never claim to cancel it or start another action.
            return Action::None;
        }
        if quit_key(key) {
            return Action::Quit;
        }
        if self.busy.is_some() {
            // While reading, keep the current comparison and its selection
            // stable. Only quit is available; confirmation requires a preview.
            return Action::None;
        }
        if let Some(preview) = &mut self.preview {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter
                    if self.can_confirm && confirmation_key(key) =>
                {
                    return Action::Execute;
                }
                KeyCode::Char('n') | KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.preview = None;
                    self.can_confirm = false;
                    self.notice = None;
                }
                KeyCode::Down | KeyCode::Char('j') => preview.scroll.down(),
                KeyCode::Up | KeyCode::Char('k') => preview.scroll.up(),
                _ => {}
            }
            return Action::None;
        }
        let help_key = key.code == KeyCode::Char('?')
            && key.kind == KeyEventKind::Press
            && (key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT);
        if let Some(panel) = &mut self.panel {
            let close_key = key.kind == KeyEventKind::Press
                && (key.code == KeyCode::Esc
                    || (matches!(panel, ReadOnlyPanel::Detail { .. })
                        && key.code == KeyCode::Enter
                        && key.modifiers == KeyModifiers::NONE)
                    || (matches!(panel, ReadOnlyPanel::Help(_)) && help_key));
            if close_key {
                self.panel = None;
            } else {
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => panel.scroll_mut().down(),
                    KeyCode::Up | KeyCode::Char('k') => panel.scroll_mut().up(),
                    _ => {}
                }
            }
            return Action::None;
        }
        if help_key {
            self.panel = Some(ReadOnlyPanel::Help(PanelScroll::default()));
            return Action::None;
        }
        if key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Press
            && key.modifiers == KeyModifiers::NONE
            && self.has_snapshot
            && !self.must_refresh
            && self.error.is_none()
        {
            if let Some(row) = self.selection.selected().and_then(|index| {
                self.rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| !self.differences_only || row.status != Status::Same)
                    .nth(index)
                    .map(|(row, _)| row)
            }) {
                self.panel = Some(ReadOnlyPanel::Detail {
                    row,
                    scroll: PanelScroll::default(),
                });
            }
            return Action::None;
        }
        let count = self.entries().len();
        let index = self.selection.selected().unwrap_or(0);
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self
                .selection
                .select((count > 0).then_some((index + 1).min(count.saturating_sub(1)))),
            KeyCode::Up | KeyCode::Char('k') => self
                .selection
                .select((count > 0).then_some(index.saturating_sub(1))),
            KeyCode::Char('d') if key.kind == KeyEventKind::Press => self.toggle_filter(),
            KeyCode::Char('r') if key.kind == KeyEventKind::Press && self.busy.is_none() => {
                return Action::Refresh;
            }
            KeyCode::Tab
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
            {
                return Action::SelectNode;
            }
            KeyCode::Char('e')
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
            {
                return Action::Edit;
            }
            KeyCode::Char('a') | KeyCode::Char('s')
                if key.kind == KeyEventKind::Press
                    && key.modifiers == KeyModifiers::NONE
                    && self.busy.is_none()
                    && self.has_snapshot
                    && !self.must_refresh
                    && self.error.is_none() =>
            {
                return Action::Prepare(if key.code == KeyCode::Char('a') {
                    Direction::Apply
                } else {
                    Direction::Save
                });
            }
            _ => {}
        }
        Action::None
    }

    fn render_comparison(&mut self, frame: &mut Frame, target: &str, path: &Path) {
        let area = frame.area();
        let narrow = area.width < 48;
        let area = if self.show_target && (narrow || area.height < 10) {
            let [node, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
            frame.render_widget(
                Paragraph::new(target).style(Style::default().fg(LIVE_COLOR)),
                node,
            );
            rest
        } else {
            area
        };
        if self.error.is_some() && (narrow || area.height < 8) {
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            frame.render_widget(
                Paragraph::new(self.state_label())
                    .style(Style::default().fg(Color::Red))
                    .wrap(Wrap { trim: false }),
                body,
            );
            frame.render_widget(
                Paragraph::new("r: refresh | q: quit | Tab: node | e: edit | ?: help"),
                footer,
            );
            return;
        }
        // Reading replaces only the footer; do not resize the table to show
        // an intermediate loading message.
        let show_status = self.notice.is_some()
            || self.error.is_some()
            || (self.busy.is_none() && (!self.has_snapshot || self.must_refresh));
        let status_height = if !show_status {
            0
        } else if area.height >= 10 && self.error.is_some() {
            3
        } else {
            1
        };
        let [table_area, status, footer] = Layout::vertical([
            Constraint::Min(2),
            Constraint::Length(status_height),
            Constraint::Length(1),
        ])
        .areas(area);
        if show_status {
            let color = if self.error.is_some() {
                Color::Red
            } else if self.busy.is_some() || self.must_refresh {
                Color::Yellow
            } else {
                Color::Green
            };
            let label = self.state_label();
            let label = if status_height == 1 {
                label.replace('\n', " | ")
            } else {
                label
            };
            frame.render_widget(
                Paragraph::new(label)
                    .style(Style::default().fg(color))
                    .wrap(Wrap { trim: false }),
                status,
            );
        }
        let entries = self.entries();
        let rows: Vec<_> = entries
            .iter()
            .map(|entry| {
                let (symbol, style) = status_marker(entry.status);
                Row::new([
                    Cell::from(symbol).style(style),
                    Cell::from(entry.name.escape_debug().to_string()),
                    Cell::from(if narrow {
                        compact_types(entry)
                    } else {
                        types(entry)
                    }),
                    Cell::from(value(entry.file.as_ref()).to_owned()),
                    Cell::from(value(entry.live.as_ref()).to_owned()),
                ])
            })
            .collect();
        let (headers, widths) = if narrow {
            (
                ["S", "Parameter", "Type", "File", "Live"],
                [
                    Constraint::Length(1),
                    Constraint::Fill(3),
                    Constraint::Length(6),
                    Constraint::Fill(1),
                    Constraint::Fill(1),
                ],
            )
        } else {
            (
                ["S", "Parameter", "Type", "File YAML", "Live ROS"],
                [
                    Constraint::Length(1),
                    Constraint::Fill(3),
                    Constraint::Fill(2),
                    Constraint::Fill(2),
                    Constraint::Fill(2),
                ],
            )
        };
        let header = Row::new([
            Cell::from(headers[0]),
            Cell::from(headers[1]),
            Cell::from(headers[2]),
            Cell::from(headers[3]).style(Style::default().fg(FILE_COLOR)),
            Cell::from(headers[4]).style(Style::default().fg(LIVE_COLOR)),
        ])
        .style(Style::default().add_modifier(Modifier::BOLD));
        let mut table = Table::new(rows, widths)
            .header(header)
            .row_highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");
        if !narrow && area.height >= 10 {
            let filter = if self.differences_only {
                "Differences only"
            } else {
                "All parameters"
            };
            let selected = self.selection.selected().map_or(0, |index| index + 1);
            let block = Block::bordered()
                .title_top(padded_title(Line::from(Span::styled(
                    format!("{filter} ({}) | {target} <-> {path:?}", entries.len()),
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ))))
                .title_bottom(bottom_position(format!("{selected} of {}", entries.len())));
            table = table.block(block);
        }
        frame.render_stateful_widget(table, table_area, &mut self.selection);
        if self.has_snapshot && self.entries().is_empty() && table_area.height >= 4 {
            let message = if self.differences_only {
                "No differences"
            } else {
                "No parameters"
            };
            let message_area = ratatui::layout::Rect::new(
                table_area.x + 2,
                table_area.y + if !narrow && area.height >= 10 { 2 } else { 1 },
                table_area.width.saturating_sub(4),
                1,
            );
            frame.render_widget(Paragraph::new(message), message_area);
        }
        let controls = if let Some(job) = self.busy {
            let label = match job {
                Job::Refresh if area.width >= 56 && self.has_snapshot => {
                    "Refreshing (previous snapshot shown)"
                }
                Job::Refresh => "Refreshing...",
                Job::Prepare(Direction::Apply) => "Preparing apply...",
                Job::Prepare(Direction::Save) => "Preparing save...",
                Job::Execute | Job::RefreshAfterWrite => unreachable!(),
            };
            Line::from(vec![
                Span::styled(label, Style::default().fg(Color::Yellow)),
                Span::raw(" | q: quit"),
            ])
        } else if self.must_refresh || !self.has_snapshot {
            Line::raw("r: refresh | q: quit | Tab: node | e: edit | ?: help")
        } else {
            shortcut_line(area.width, self.differences_only)
        };
        frame.render_widget(Paragraph::new(controls), footer);
    }

    fn render(&mut self, frame: &mut Frame, target: &str, path: &Path) {
        let area = frame.area();
        self.can_confirm = false;
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            frame.render_widget(Paragraph::new("terminal too small\nResize; confirmation disabled\nq: quit (except during write)"), area);
            return;
        }
        // Only a confirmed write hides the comparison until a fresh snapshot
        // is ready. Read-only preparation leaves the comparison visible.
        if let Some(job @ (Job::Execute | Job::RefreshAfterWrite)) = self.busy {
            let short = area.height < 8;
            let [title, body, footer] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(2),
                Constraint::Length(1),
            ])
            .areas(area);
            let (heading, style, hint) = match job {
                Job::Execute => (
                    "SYNC IN PROGRESS",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                    "Wait for the result; cannot cancel",
                ),
                Job::RefreshAfterWrite => (
                    "SYNC COMPLETE",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                    "Reading updated values | q: quit",
                ),
                Job::Refresh | Job::Prepare(_) => unreachable!(),
            };
            frame.render_widget(Paragraph::new(heading).style(style), title);
            let message = Paragraph::new(self.state_label()).wrap(Wrap { trim: false });
            frame.render_widget(
                if short {
                    message
                } else {
                    message.block(Block::bordered())
                },
                body,
            );
            frame.render_widget(Paragraph::new(hint), footer);
            return;
        }
        if let Some(preview) = &mut self.preview {
            self.can_confirm = true;
            render_plan(
                frame,
                preview.plan.direction(),
                preview.plan.count(),
                preview.plan.description(),
                &mut preview.scroll,
            );
            return;
        }
        if let Some(panel) = &mut self.panel {
            match panel {
                ReadOnlyPanel::Help(scroll) => render_help(frame, scroll),
                ReadOnlyPanel::Detail { row, scroll } => {
                    render_detail(frame, &self.rows[*row], scroll);
                }
            }
            return;
        }
        self.render_comparison(frame, target, path);
    }
}

const HELP_TEXT: &str = "\
a        Apply: File -> Live\n\
s        Save: File <- Live\n\
d        Toggle differences\n\
r        Refresh\n\
j/k, ↑↓  Select or scroll\n\
Enter    Parameter details\n\
Tab      Select node in YAML\n\
e        Edit YAML in external editor\n\
q/Ctrl-C Quit\n\n\
Apply / Save confirmation:\n\
Enter/y  Confirm\n\
Esc/n    Cancel\n\n\
Status symbols:\n\
=  Same\n\
*  Different\n\
!  Type mismatch\n\
↑  File only\n\
↓  Live only";

fn render_help(frame: &mut Frame, scroll: &mut PanelScroll) {
    render_read_only_panel(
        frame,
        "Keyboard help",
        Text::raw(HELP_TEXT),
        "?/Esc: close | j/k: scroll",
        scroll,
    );
}

fn detail_value(value: &str) -> Line<'static> {
    // Avoid an unbounded scroll panel for unusually large remote values.
    const MAX_BYTES: usize = 32 * 1024;
    let mut end = value.len().min(MAX_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let mut spans = vec![Span::raw(value[..end].to_owned())];
    if end < value.len() {
        spans.push(Span::styled(
            " … [truncated]",
            Style::default().fg(Color::Yellow),
        ));
    }
    Line::from(spans)
}

fn detail_field(label: &'static str, color: Color, field: Option<&Field>) -> Vec<Line<'static>> {
    let style = Style::default().fg(color).add_modifier(Modifier::BOLD);
    match field {
        Some(field) => vec![
            Line::styled(format!("{label} ({})", field.kind), style),
            if field.kind == "not_set" {
                Line::raw("(not set)")
            } else {
                detail_value(&field.value)
            },
        ],
        None => vec![Line::styled(format!("{label} (absent)"), style)],
    }
}

fn detail_text(row: &ComparisonRow) -> Text<'static> {
    let (marker, style) = status_marker(row.status);
    let name = row.name.escape_debug().to_string();
    let mut lines = vec![
        detail_value(&name),
        Line::styled(
            format!("{marker} {}", row.status.label().replace('_', " ")),
            style,
        ),
        Line::default(),
    ];
    lines.extend(detail_field("File YAML", FILE_COLOR, row.file.as_ref()));
    lines.push(Line::default());
    lines.extend(detail_field("Live ROS", LIVE_COLOR, row.live.as_ref()));
    Text::from(lines)
}

fn render_detail(frame: &mut Frame, row: &ComparisonRow, scroll: &mut PanelScroll) {
    let controls = if frame.area().width < 40 {
        "Enter/Esc:close j/k:scroll"
    } else {
        "Enter/Esc: close | j/k: scroll"
    };
    render_read_only_panel(
        frame,
        "Parameter details",
        detail_text(row),
        controls,
        scroll,
    );
}

fn render_read_only_panel(
    frame: &mut Frame,
    heading: &'static str,
    text: Text<'_>,
    controls: &'static str,
    scroll: &mut PanelScroll,
) {
    let [title, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(2),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    frame.render_widget(
        Paragraph::new(heading).style(
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        title,
    );
    let message = Paragraph::new(text).wrap(Wrap { trim: false });
    let total = message.line_count(body.width);
    scroll.fit(total, body.height);
    frame.render_widget(message.scroll((scroll.offset, 0)), body);
    let position = format!(
        "{}/{total}",
        (usize::from(scroll.offset) + usize::from(body.height)).min(total)
    );
    let [controls_area, indicator] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(position.len() as u16 + 1),
    ])
    .areas(footer);
    frame.render_widget(Paragraph::new(controls), controls_area);
    frame.render_widget(Paragraph::new(position).right_aligned(), indicator);
}

fn render_plan(
    frame: &mut Frame,
    direction: Direction,
    count: usize,
    description: &str,
    scroll: &mut PanelScroll,
) {
    let area = frame.area();
    let bordered = area.width >= 48 && area.height >= 10;
    let [panel, footer] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(area);
    let heading = direction_heading(direction, area.width < 64, count);
    let body = if bordered {
        Block::bordered().inner(panel)
    } else {
        let [title, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(2)]).areas(panel);
        frame.render_widget(Paragraph::new(heading.clone()), title);
        body
    };

    // Measure with the same wrapping algorithm used for rendering. The
    // Ratatui version is pinned; avoid duplicating Unicode wrapping logic.
    let message = Paragraph::new(preview_text(description)).wrap(Wrap { trim: false });
    let total = message.line_count(body.width);
    scroll.fit(total, body.height);
    let first = usize::from(scroll.offset) + 1;
    let last = (usize::from(scroll.offset) + usize::from(body.height)).min(total);
    if bordered {
        let mut block = Block::bordered().title_top(padded_title(heading));
        if total > usize::from(body.height) {
            block = block.title_bottom(bottom_position(format!("{first}-{last} of {total}")));
        }
        frame.render_widget(block, panel);
    }
    frame.render_widget(message.scroll((scroll.offset, 0)), body);

    if !bordered && total > usize::from(body.height) {
        let position = format!("{last}/{total}");
        let [controls, indicator] = Layout::horizontal([
            Constraint::Min(1),
            Constraint::Length(position.len() as u16 + 1),
        ])
        .areas(footer);
        frame.render_widget(
            Paragraph::new(confirmation_controls(controls.width)),
            controls,
        );
        frame.render_widget(Paragraph::new(position).right_aligned(), indicator);
    } else {
        frame.render_widget(Paragraph::new(confirmation_controls(footer.width)), footer);
    }
}

type Prepared = std::result::Result<(Plan, Vec<ComparisonRow>), String>;

enum Output {
    Refreshed(Snapshot),
    Prepared(Prepared),
    Executed(std::result::Result<String, String>),
}

impl Output {
    fn failure(job: Job, error: String) -> Self {
        match job {
            Job::Refresh | Job::RefreshAfterWrite => Self::Refreshed(Err(error)),
            Job::Prepare(_) => Self::Prepared(Err(error)),
            Job::Execute => Self::Executed(Err(error)),
        }
    }
}

struct Worker {
    job: Job,
    receiver: Receiver<Output>,
    thread: JoinHandle<()>,
}

fn finish(app: &mut App, output: Output) {
    match output {
        Output::Refreshed(result) => app.finish_refresh(result),
        Output::Prepared(result) => app.finish_prepare(result),
        Output::Executed(result) => app.finish_execute(result),
    }
}

fn start_work(
    app: &mut App,
    pending: &mut Option<Worker>,
    job: Job,
    path: &Path,
    target: &str,
    plan: Option<Plan>,
) {
    if pending.is_some() {
        return;
    }
    if job != Job::RefreshAfterWrite {
        app.notice = None;
    }
    app.error = None;
    if job == Job::Refresh {
        app.begin_refresh();
    } else {
        app.busy = Some(job);
    }
    let path = path.to_owned();
    let target = target.to_owned();
    let (sender, receiver) = mpsc::channel();
    match thread::Builder::new()
        .name("anbai-tui-worker".into())
        .spawn(move || {
            let output = match job {
                Job::Refresh | Job::RefreshAfterWrite => Output::Refreshed(
                    comparison_snapshot(&path, &target).map_err(|e| e.to_string()),
                ),
                Job::Prepare(direction) => Output::Prepared(
                    Plan::prepare(&path, &target, direction).map_err(|e| e.to_string()),
                ),
                Job::Execute => Output::Executed(
                    plan.ok_or_else(|| "missing confirmed plan".to_owned())
                        .and_then(|plan| plan.execute().map_err(|e| e.to_string())),
                ),
            };
            let _ = sender.send(output);
        }) {
        Ok(thread) => {
            *pending = Some(Worker {
                job,
                receiver,
                thread,
            })
        }
        Err(error) => finish(
            app,
            Output::failure(
                job,
                format!("worker not started: {error}; no write attempted"),
            ),
        ),
    }
}

fn worker_failure(job: Job) -> Output {
    let message = if job == Job::Execute {
        "write outcome unknown: worker disconnected or panicked; compare before retrying"
    } else {
        "read worker disconnected or panicked"
    };
    Output::failure(job, message.into())
}

fn poll_work(app: &mut App, pending: &mut Option<Worker>) -> Option<Job> {
    let worker = pending.as_ref()?;
    let job = worker.job;
    let output = match worker.receiver.try_recv() {
        Ok(output) => output,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => worker_failure(worker.job),
    };
    if let Some(worker) = pending.take() {
        if worker.thread.join().is_err() {
            finish(app, worker_failure(worker.job));
            return Some(job);
        }
    }
    finish(app, output);
    Some(job)
}

enum SessionExit {
    Quit,
    Edit,
    SelectNode,
}

fn open_editor(file: &Path) -> String {
    let result = (|| {
        let file = path::absolute(file)?;
        let mut command = env::var_os("VISUAL")
            .filter(|value| !value.is_empty())
            .or_else(|| env::var_os("EDITOR").filter(|value| !value.is_empty()))
            .unwrap_or_else(|| "vi".into());
        // The user-configured editor command may include flags. Pass the file
        // as a separate shell argument, never interpolate its path into code.
        command.push(" \"$1\"");
        Command::new("sh")
            .arg("-c")
            .arg(command)
            .arg("anbai-editor")
            .arg(file)
            .status()
    })();
    match result {
        Ok(status) if status.success() => "Editor closed".into(),
        Ok(status) => format!("Editor exited ({status})"),
        Err(error) => format!("Editor could not start: {error}"),
    }
}

enum NodeSelection {
    Chosen(String),
    Back,
    Quit,
}

fn choose_node(path: &Path, current: Option<&str>) -> Result<NodeSelection> {
    let names = preview::node_names(path)?;
    let mut selected = ListState::default();
    selected.select(Some(
        current
            .and_then(|name| names.iter().position(|candidate| candidate == name))
            .unwrap_or(0),
    ));
    let result: io::Result<NodeSelection> = ratatui::run(|terminal| {
        loop {
            terminal.draw(|frame| {
                let area = frame.area();
                if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
                    frame.render_widget(
                        Paragraph::new("terminal too small\nEsc: back | q: quit"),
                        area,
                    );
                    return;
                }
                let [heading, rows, footer] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Min(2),
                    Constraint::Length(1),
                ])
                .areas(area);
                frame.render_widget(
                    Paragraph::new("Select node (YAML)").style(
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    heading,
                );
                let list = List::new(names.iter().map(String::as_str))
                    .highlight_style(Style::default().bg(Color::DarkGray))
                    .highlight_symbol("> ");
                frame.render_stateful_widget(list, rows, &mut selected);
                frame.render_widget(Paragraph::new("Enter:select Esc:back q:quit"), footer);
            })?;
            if let Event::Key(key) = event::read()? {
                if quit_key(key) {
                    return Ok(NodeSelection::Quit);
                }
                if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                    continue;
                }
                if key.code == KeyCode::Esc {
                    return Ok(NodeSelection::Back);
                }
                let size = terminal.size()?;
                if size.width < MIN_WIDTH || size.height < MIN_HEIGHT {
                    continue;
                }
                let index = selected.selected().unwrap_or(0);
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => {
                        selected.select(Some((index + 1).min(names.len() - 1)));
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected.select(Some(index.saturating_sub(1)));
                    }
                    KeyCode::Enter
                        if key.kind == KeyEventKind::Press
                            && key.modifiers == KeyModifiers::NONE =>
                    {
                        return Ok(NodeSelection::Chosen(names[index].clone()));
                    }
                    _ => {}
                }
            }
        }
    });
    Ok(result?)
}

pub(super) fn run(path: &Path, target: Option<&str>) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("TUI requires a terminal".into());
    }
    let mut from_picker = target.is_none();
    let mut target = match target {
        Some(name) => name.to_owned(),
        None => match choose_node(path, None)? {
            NodeSelection::Chosen(name) => name,
            NodeSelection::Back | NodeSelection::Quit => return Ok(()),
        },
    };
    let mut app = App::new();
    app.show_target = from_picker;
    let mut pending = None;
    let mut editor_notice = None;
    let result: io::Result<()> = loop {
        let session: io::Result<SessionExit> = ratatui::run(|terminal| {
            // Do not reuse editor keystrokes as TUI shortcuts.
            if editor_notice.is_some() || from_picker {
                while event::poll(Duration::ZERO)? {
                    event::read()?;
                }
            }
            from_picker = false;
            let target = target.as_str();
            start_work(&mut app, &mut pending, Job::Refresh, path, target, None);
            app.notice = editor_notice.take();
            loop {
                let completed = poll_work(&mut app, &mut pending);
                if matches!(completed, Some(Job::Prepare(_))) && app.preview.is_some() {
                    // Discard key events already queued during preparation, before
                    // showing the confirm screen. A quit remains a safe action.
                    while event::poll(Duration::ZERO)? {
                        if let Event::Key(key) = event::read()?
                            && quit_key(key)
                        {
                            return Ok(SessionExit::Quit);
                        }
                    }
                }
                if completed == Some(Job::Execute) && app.error.is_none() {
                    // Refresh the comparison once, without clearing the terminal or repeating the write.
                    start_work(
                        &mut app,
                        &mut pending,
                        Job::RefreshAfterWrite,
                        path,
                        target,
                        None,
                    );
                }
                terminal.draw(|frame| app.render(frame, target, path))?;
                if event::poll(Duration::from_millis(100))? {
                    if let Event::Key(key) = event::read()? {
                        let size = terminal.size()?;
                        if size.width < MIN_WIDTH || size.height < MIN_HEIGHT {
                            app.can_confirm = false;
                        }
                        match app.handle(key) {
                            Action::Quit => return Ok(SessionExit::Quit),
                            Action::Edit => return Ok(SessionExit::Edit),
                            Action::SelectNode => return Ok(SessionExit::SelectNode),
                            Action::Refresh => {
                                start_work(&mut app, &mut pending, Job::Refresh, path, target, None)
                            }
                            Action::Prepare(direction) => start_work(
                                &mut app,
                                &mut pending,
                                Job::Prepare(direction),
                                path,
                                target,
                                None,
                            ),
                            Action::Execute => {
                                if let Some(preview) = app.preview.take() {
                                    app.can_confirm = false;
                                    start_work(
                                        &mut app,
                                        &mut pending,
                                        Job::Execute,
                                        path,
                                        target,
                                        Some(preview.plan),
                                    );
                                }
                            }
                            Action::None => {}
                        }
                    }
                }
            }
        });
        match session {
            Ok(SessionExit::Quit) => break Ok(()),
            Ok(SessionExit::Edit) => {
                // The session restored the terminal; no worker or write is active.
                editor_notice = Some(open_editor(path));
            }
            Ok(SessionExit::SelectNode) => {
                // Never carry a snapshot or prepared plan across different nodes.
                match choose_node(path, Some(&target)) {
                    Ok(NodeSelection::Chosen(name)) => {
                        if target != name {
                            target = name;
                            app = App::new();
                        }
                        app.show_target = true;
                    }
                    Ok(NodeSelection::Back) => {}
                    Ok(NodeSelection::Quit) => break Ok(()),
                    Err(error) => editor_notice = Some(format!("Node selection failed: {error}")),
                }
                from_picker = true;
            }
            Err(error) => break Err(error),
        }
    };
    // Restore the terminal before joining any bounded in-flight work.
    if let Some(worker) = pending {
        let job = worker.job;
        let joined = worker.thread.join();
        if job == Job::Execute {
            // Terminal failure must not mask a potentially accepted write.
            let message = if joined.is_ok() {
                match worker.receiver.try_recv() {
                    Ok(Output::Executed(Ok(message))) | Ok(Output::Executed(Err(message))) => {
                        message
                    }
                    _ => "write outcome unknown; compare before retrying".into(),
                }
            } else {
                "write outcome unknown; compare before retrying".into()
            };
            return Err(format!(
                "terminal stopped during write: {message}; compare before retrying"
            )
            .into());
        }
    }
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn entry(name: &str, status: Status) -> ComparisonRow {
        ComparisonRow {
            name: name.into(),
            status,
            file: Some(Field {
                kind: "double",
                value: "1.0".into(),
            }),
            live: Some(Field {
                kind: "double",
                value: "2.0".into(),
            }),
        }
    }

    fn display(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| app.render(frame, "/robot/controller", Path::new("robot.yaml")))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn filtering_and_refresh_preserve_selected_identity() {
        let mut app = App::new();
        app.finish_refresh(Ok(vec![
            entry("a", Status::Same),
            entry("b", Status::Different),
        ]));
        app.handle(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.toggle_filter();
        assert_eq!(app.selected_name().as_deref(), Some("b"));
        app.begin_refresh();
        assert!(app.state_label().contains("previous snapshot"));
        assert!(app.handle(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)) == Action::None);
        app.finish_refresh(Ok(vec![
            entry("aa", Status::FileOnly),
            entry("b", Status::Different),
        ]));
        assert_eq!(app.selected_name().as_deref(), Some("b"));
        app.finish_refresh(Err("failed\ncontrol".into()));
        assert!(app.state_label().contains("stale snapshot"));
        assert!(app.state_label().contains("failed\\ncontrol"));
        assert_eq!(app.selected_name().as_deref(), Some("b"));
        assert!(app.handle(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)) == Action::Quit);
    }

    #[test]
    fn keyboard_help_is_read_only_and_scrolls_at_minimum_size() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.finish_refresh(Ok(vec![
            entry("first", Status::Same),
            entry("second", Status::Different),
        ]));
        app.handle(key(KeyCode::Down));
        assert!(app.handle(key(KeyCode::Char('?'))) == Action::None);
        let full = display(&mut app, 80, 24);
        assert!(full.contains("Apply / Save confirmation:"));
        assert!(full.contains("Enter/y  Confirm"));
        assert!(full.contains("Esc/n    Cancel"));
        let initial = display(&mut app, 32, 5);
        assert!(initial.contains("Keyboard help"));
        assert!(initial.contains("Apply: File -> Live"));
        assert!(!app.can_confirm);
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('s'),
            KeyCode::Char('r'),
            KeyCode::Enter,
            KeyCode::Char('y'),
            KeyCode::Char('n'),
        ] {
            assert!(app.handle(key(code)) == Action::None);
        }
        for _ in 0..40 {
            app.handle(key(KeyCode::Down));
        }
        let end = display(&mut app, 32, 5);
        assert!(end.contains("Live only"));
        assert!(app.handle(key(KeyCode::Esc)) == Action::None);
        assert_eq!(app.selected_name().as_deref(), Some("second"));
        assert!(app.panel.is_none());
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply));
        app.begin_refresh();
        app.handle(key(KeyCode::Char('?')));
        assert!(app.panel.is_none());
    }

    #[test]
    fn selected_parameter_details_preserve_filter_and_never_write() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut row = entry("long.parameter.name", Status::TypeMismatch);
        row.file = Some(Field {
            kind: "string",
            value: "\"-3\"".into(),
        });
        row.live = Some(Field {
            kind: "integer",
            value: "-3".into(),
        });
        app.finish_refresh(Ok(vec![entry("first", Status::Same), row]));
        app.toggle_filter();
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        let full = display(&mut app, 80, 24);
        assert!(full.contains("Parameter details"));
        assert!(full.contains("long.parameter.name"));
        assert!(full.contains("type mismatch"));
        assert!(full.contains("File YAML (string)"));
        assert!(full.contains("\"-3\""));
        assert!(full.contains("Live ROS (integer)"));
        assert!(!app.can_confirm);
        for code in [
            KeyCode::Char('a'),
            KeyCode::Char('s'),
            KeyCode::Char('r'),
            KeyCode::Char('y'),
            KeyCode::Char('n'),
            KeyCode::Char('d'),
            KeyCode::Char('e'),
        ] {
            assert!(app.handle(key(code)) == Action::None);
        }
        display(&mut app, 32, 5);
        for _ in 0..40 {
            app.handle(key(KeyCode::Down));
        }
        let end = display(&mut app, 32, 5);
        assert!(end.contains("Live ROS (integer)"));
        assert!(end.contains("-3"));
        assert!(app.handle(key(KeyCode::Esc)) == Action::None);
        assert!(app.panel.is_none());
        assert!(app.differences_only);
        assert_eq!(app.selected_name().as_deref(), Some("long.parameter.name"));
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        assert!(app.panel.is_none());
    }

    #[test]
    fn parameter_details_distinguish_absence_and_not_set_and_bound_large_values() {
        let mut row = entry("unset", Status::LiveOnly);
        row.file = None;
        row.live = Some(Field {
            kind: "not_set",
            value: String::new(),
        });
        let text = detail_text(&row);
        let line_text = |line: &Line<'_>| -> String {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };
        let lines: Vec<_> = text.lines.iter().map(line_text).collect();
        assert!(lines.iter().any(|line| line == "File YAML (absent)"));
        assert!(lines.iter().any(|line| line == "Live ROS (not_set)"));
        assert!(lines.iter().any(|line| line == "(not set)"));
        let large = "あ".repeat(20_000);
        let displayed = line_text(&detail_value(&large));
        assert!(displayed.ends_with(" … [truncated]"));
        assert!(displayed.len() < large.len());
    }

    #[test]
    fn no_write_shortcut_without_snapshot_or_while_busy() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::None);
        assert!(app.handle(key(KeyCode::Char('e'))) == Action::Edit);
        app.finish_refresh(Ok(vec![entry("a", Status::Different)]));
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply));
        assert!(app.handle(key(KeyCode::Char('s'))) == Action::Prepare(Direction::Save));
        assert!(app.handle(key(KeyCode::Char('y'))) == Action::None);
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        assert!(matches!(app.panel, Some(ReadOnlyPanel::Detail { .. })));
        assert!(app.handle(key(KeyCode::Esc)) == Action::None);
        assert!(app.panel.is_none());
        app.busy = Some(Job::Execute);
        assert!(app.handle(key(KeyCode::Char('e'))) == Action::None);
        assert!(app.handle(key(KeyCode::Char('q'))) == Action::None);
        app.finish_execute(Err("write outcome unknown".into()));
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::None);
        assert!(app.handle(key(KeyCode::Char('r'))) == Action::Refresh);
    }

    #[test]
    fn typed_columns_align_values_and_status_colors() {
        let mut app = App::new();
        let mut a = entry("a", Status::Different);
        let mut b = entry("b", Status::TypeMismatch);
        a.file = Some(Field {
            kind: "bool",
            value: "true".into(),
        });
        b.file = Some(Field {
            kind: "integer_array",
            value: "[9]".into(),
        });
        app.finish_refresh(Ok(vec![a, b]));
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        terminal
            .draw(|frame| app.render(frame, "/robot/controller", Path::new("robot.yaml")))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let lines: Vec<String> = (0..24)
            .map(|y| (0..110).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        let (y1, x1) = lines
            .iter()
            .enumerate()
            .find_map(|(y, line)| line.find("true").map(|x| (y, x)))
            .unwrap();
        let (y2, x2) = lines
            .iter()
            .enumerate()
            .find_map(|(y, line)| line.find("[9]").map(|x| (y, x)))
            .unwrap();
        assert_eq!(x1, x2);
        // Buffer coordinates are cells, not UTF-8 byte offsets (the table has borders).
        let status1 = lines[y1].chars().position(|c| c == '*').unwrap();
        let status2 = lines[y2].chars().position(|c| c == '!').unwrap();
        assert_eq!(status1, status2);
        assert_eq!(buffer[(status1 as u16, y1 as u16)].fg, Color::Yellow);
        assert_eq!(buffer[(status2 as u16, y2 as u16)].fg, Color::Red);
    }

    #[test]
    fn successful_write_refresh_keeps_notice_and_failure_is_stale() {
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("a", Status::Different)]));
        app.finish_execute(Ok("applied 1 parameter(s)".into()));
        app.busy = Some(Job::RefreshAfterWrite);
        assert!(app.state_label().contains("Refreshing after write"));
        assert!(app.state_label().contains("applied 1 parameter(s)"));
        let screen = display(&mut app, 100, 24);
        assert!(screen.contains("SYNC COMPLETE"));
        assert!(screen.contains("Refreshing after write"));
        assert!(!screen.contains("File YAML"));
        assert!(!app.can_confirm);
        app.finish_refresh(Err("network error".into()));
        assert!(app.state_label().contains("stale snapshot"));
        assert!(app.state_label().contains("applied 1 parameter(s)"));
        assert!(app.must_refresh);
        app.begin_refresh();
        app.finish_refresh(Ok(vec![entry("a", Status::Same)]));
        assert!(!app.must_refresh);
    }

    #[test]
    fn sync_transitions_hide_previous_values_and_disable_confirmation() {
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("old_gain", Status::Different)]));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (direction, label) in [
            (Direction::Apply, "Preparing apply..."),
            (Direction::Save, "Preparing save..."),
        ] {
            for (width, height) in [(100, 24), (32, 5)] {
                app.busy = None;
                let before = display(&mut app, width, height);
                app.busy = Some(Job::Prepare(direction));
                let during = display(&mut app, width, height);
                assert_eq!(
                    before
                        .lines()
                        .take(usize::from(height - 1))
                        .collect::<Vec<_>>(),
                    during
                        .lines()
                        .take(usize::from(height - 1))
                        .collect::<Vec<_>>()
                );
                let footer = during.lines().last().unwrap();
                assert!(footer.contains(label), "{during}");
                assert!(footer.contains("q: quit"), "{during}");
                assert!(!footer.contains("a: apply"));
                assert!(!app.can_confirm);
                for code in [
                    KeyCode::Char('y'),
                    KeyCode::Enter,
                    KeyCode::Char('a'),
                    KeyCode::Char('s'),
                    KeyCode::Char('r'),
                    KeyCode::Char('d'),
                    KeyCode::Down,
                ] {
                    assert!(app.handle(key(code)) == Action::None);
                }
                assert!(app.handle(key(KeyCode::Char('q'))) == Action::Quit);
            }
        }
        app.busy = Some(Job::Execute);
        let screen = display(&mut app, 100, 24);
        assert!(screen.contains("Write in progress"));
        assert!(!screen.contains("old_gain"));
        assert!(app.handle(key(KeyCode::Char('q'))) == Action::None);
        app.finish_execute(Ok("applied 1 parameter(s)".into()));
        app.busy = Some(Job::RefreshAfterWrite);
        let screen = display(&mut app, 100, 24);
        assert!(!screen.contains("old_gain"));
        assert!(app.handle(key(KeyCode::Char('y'))) == Action::None);
        app.finish_refresh(Ok(vec![entry("new_gain", Status::Same)]));
        let screen = display(&mut app, 100, 24);
        assert!(screen.contains("new_gain"));
        assert!(screen.contains("a: apply"));
        assert!(!screen.contains("old_gain"));
    }

    #[test]
    fn confirmation_requires_unmodified_press() {
        for code in [KeyCode::Enter, KeyCode::Char('y')] {
            let key = KeyEvent::new(code, KeyModifiers::NONE);
            assert!(confirmation_key(key));
            assert!(!confirmation_key(KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key
            }));
            assert!(!confirmation_key(KeyEvent {
                kind: KeyEventKind::Release,
                ..key
            }));
            assert!(!confirmation_key(KeyEvent::new(
                code,
                KeyModifiers::CONTROL
            )));
        }
        assert!(!confirmation_key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn confirmation_layout_and_direction() {
        for (direction, arrow) in [(Direction::Apply, " -> "), (Direction::Save, " <- ")] {
            for compact in [true, false] {
                let heading = direction_heading(direction, compact, 2);
                let color = if direction == Direction::Apply {
                    LIVE_COLOR
                } else {
                    FILE_COLOR
                };
                assert_eq!(heading.spans[0].style.fg, Some(color));
                let title = heading.to_string();
                assert!(title.contains(if compact { arrow.trim() } else { arrow }));
                assert!(title.contains("CONFIRM"));
                if compact {
                    assert!(title.len() <= usize::from(MIN_WIDTH));
                } else {
                    assert!(title.contains("2 parameter(s)"));
                }
            }
        }
        assert!(confirmation_controls(MIN_WIDTH).to_string().len() <= usize::from(MIN_WIDTH));
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("a", Status::Different)]));
        assert!(app.state_label().is_empty());
        app.finish_execute(Ok("applied 1 parameter(s)".into()));
        app.finish_refresh(Ok(vec![entry("a", Status::Same)]));
        assert_eq!(app.state_label(), "applied 1 parameter(s)");
    }

    #[test]
    fn preview_scroll_is_bounded_by_wrapped_content_and_viewport() {
        let description = (0..20)
            .map(|index| format!("line {index}: {}", "日本語 test ".repeat(8)))
            .collect::<Vec<_>>()
            .join("\n");
        let draw = |scroll: &mut PanelScroll, width, height| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| render_plan(frame, Direction::Save, 2, &description, scroll))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let screen = (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            (
                screen,
                buffer[(if width >= 48 && height >= 10 { 2 } else { 0 }, 0)].fg,
            )
        };
        let mut scroll = PanelScroll::default();
        let (start, color) = draw(&mut scroll, 100, 12);
        assert!(start.starts_with("┌─CONFIRM Save:"));
        assert_eq!(color, FILE_COLOR);
        assert!(start.contains("1-9 of "));
        assert!(scroll.max > 0);
        for _ in 0..200 {
            scroll.down();
        }
        let end_offset = scroll.offset;
        assert_eq!(end_offset, scroll.max);
        let (end, _) = draw(&mut scroll, 100, 12);
        assert!(end.contains("line 19"), "{end}");
        scroll.down();
        assert_eq!(end_offset, scroll.offset);
        let (small, _) = draw(&mut scroll, 32, 5);
        let footer = small.lines().last().unwrap();
        assert!(footer.contains("Enter/y:write"));
        assert!(footer.contains("Esc:no"));
        assert!(footer.contains('/'));
        for _ in 0..200 {
            scroll.down();
        }
        let (small_end, _) = draw(&mut scroll, 32, 5);
        let last = small_end
            .lines()
            .last()
            .unwrap()
            .split_whitespace()
            .last()
            .unwrap();
        let (visible, total) = last.split_once('/').unwrap();
        assert_eq!(visible, total);
        assert!(!small_end.lines().nth(1).unwrap().trim().is_empty());
        let (large, _) = draw(&mut scroll, 160, 80);
        assert_eq!(scroll.offset, 0);
        assert_eq!(scroll.max, 0);
        assert!(large.contains("line 0") && large.contains("line 19"));
        scroll.up();
        assert_eq!(scroll.offset, 0);
    }

    #[test]
    fn render_all_states_and_narrow_screen() {
        let mut app = App::new();
        app.begin_refresh();
        assert!(display(&mut app, 100, 24).contains("Refreshing"));
        app.finish_refresh(Ok(vec![
            entry("enabled", Status::Same),
            entry("gain", Status::Different),
            entry("label", Status::TypeMismatch),
            entry("limit", Status::FileOnly),
            entry("use_sim_time", Status::LiveOnly),
        ]));
        let screen = display(&mut app, 100, 24);
        assert!(screen.starts_with("┌─All parameters (5)"));
        assert!(screen.contains("1 of 5─┘"));
        app.handle(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(display(&mut app, 100, 24).contains("2 of 5─┘"));
        for label in [
            "All parameters",
            "File YAML",
            "Live ROS",
            "enabled",
            "gain",
            "label",
            "limit",
            "use_sim_time",
        ] {
            assert!(screen.contains(label), "{screen}");
        }
        for (name, marker) in [
            ("enabled", "="),
            ("gain", "*"),
            ("label", "!"),
            ("limit", "↑"),
            ("use_sim_time", "↓"),
        ] {
            let row = screen.lines().find(|line| line.contains(name)).unwrap();
            let words: Vec<_> = row.split_whitespace().collect();
            assert!(words.windows(2).any(|pair| pair == [marker, name]), "{row}");
        }
        app.toggle_filter();
        assert!(!display(&mut app, 100, 24).contains("enabled"));
        assert!(display(&mut app, 30, 8).contains("terminal too small"));
        app.toggle_filter();
        let wide_short = display(&mut app, 100, 8);
        assert!(wide_short.contains("File YAML"));
        assert!(wide_short.contains("a: apply"));
        assert!(!wide_short.contains("terminal too small"));
        let narrow_short = display(&mut app, 40, 10);
        assert!(narrow_short.contains("File"));
        assert!(narrow_short.contains("Live"));
        assert!(narrow_short.contains("double"));
        assert!(narrow_short.contains("a: apply"));
        assert!(!narrow_short.contains("terminal too small"));
        let minimal = display(&mut app, 32, 5);
        assert!(
            minimal.lines().next().unwrap().contains("Parameter"),
            "{minimal}"
        );
        assert!(minimal.contains(app.selected_name().unwrap().as_str()));
        assert!(minimal.contains("double"));
        assert!(minimal.contains("a: apply"));
        assert!(!minimal.contains("anbai |"));
        assert!(minimal.lines().last().unwrap().contains("q ?"), "{minimal}");
        assert!(
            minimal.lines().last().unwrap().contains("d: All"),
            "{minimal}"
        );
        assert!(!screen.contains("File: "));
        assert!(!screen.contains("Live: "));
        assert!(!minimal.contains("Snapshot ready"));
        assert!(display(&mut app, 32, 4).contains("terminal too small"));
        let before_refresh = display(&mut app, 32, 5);
        app.begin_refresh();
        let busy = display(&mut app, 32, 5);
        assert_eq!(
            before_refresh.lines().take(4).collect::<Vec<_>>(),
            busy.lines().take(4).collect::<Vec<_>>()
        );
        assert!(busy.contains("Refreshing"));
        assert!(busy.contains("q: quit"));
        assert!(!app.can_confirm);
    }
}
