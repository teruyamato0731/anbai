//! Interactive typed comparison with explicit, one-shot apply/save confirmation.

use crate::{
    Result,
    compare::{ComparisonRow, Field, Status},
    comparison_snapshot,
    write::{Direction, Plan},
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Cell, Paragraph, Row, Table, TableState, Wrap},
};
use std::{
    io::{self, IsTerminal},
    path::Path,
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
    scroll: u16,
}

fn status_style(status: Status) -> Style {
    Style::default().fg(match status {
        Status::Same => Color::Green,
        Status::Different => Color::Yellow,
        Status::TypeMismatch => Color::Red,
        Status::FileOnly | Status::LiveOnly => Color::Cyan,
    })
}

fn direction_style(direction: Direction) -> Style {
    Style::default()
        .fg(match direction {
            Direction::Apply => Color::Cyan,
            Direction::Save => Color::Magenta,
        })
        .add_modifier(Modifier::BOLD)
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

fn selected_details(entry: &ComparisonRow) -> Text<'static> {
    Text::from(vec![
        Line::from(vec![
            Span::raw(format!("{}: ", entry.name.escape_debug())),
            Span::styled(entry.status.label(), status_style(entry.status)),
        ]),
        Line::from(vec![
            Span::styled("File: ", Style::default().fg(Color::Cyan)),
            Span::raw(format!(
                "{:<13}  {}",
                kind(entry.file.as_ref()),
                value(entry.file.as_ref())
            )),
        ]),
        Line::from(vec![
            Span::styled("Live: ", Style::default().fg(Color::Magenta)),
            Span::raw(format!(
                "{:<13}  {}",
                kind(entry.live.as_ref()),
                value(entry.live.as_ref())
            )),
        ]),
    ])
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
    error: Option<String>,
    notice: Option<String>,
    must_refresh: bool,
    can_confirm: bool,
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
            error: None,
            notice: None,
            must_refresh: false,
            can_confirm: false,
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
                    self.preview = Some(Preview { plan, scroll: 0 });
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
            return format!("{}\nSnapshot ready (r: refresh)", notice.escape_debug());
        }
        if self.has_snapshot {
            "Snapshot ready (r: refresh)".into()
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
        if key.code == KeyCode::Char('q')
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            return Action::Quit;
        }
        if matches!(self.busy, Some(Job::Prepare(_) | Job::RefreshAfterWrite)) {
            // These transitions have their own screen; do not mutate the
            // hidden comparison or accept a queued confirmation.
            return Action::None;
        }
        if let Some(preview) = &mut self.preview {
            match key.code {
                KeyCode::Char('y')
                    if key.kind == KeyEventKind::Press
                        && key.modifiers == KeyModifiers::NONE
                        && self.can_confirm =>
                {
                    return Action::Execute;
                }
                KeyCode::Char('n') | KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.preview = None;
                    self.can_confirm = false;
                    self.notice = Some("Cancelled; no write".into());
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    preview.scroll = preview
                        .scroll
                        .saturating_add(1)
                        .min(preview.plan.description().len() as u16)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    preview.scroll = preview.scroll.saturating_sub(1)
                }
                _ => {}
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

    fn render_compact(&mut self, frame: &mut Frame) {
        let area = frame.area();
        if self.error.is_some() {
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            frame.render_widget(
                Paragraph::new(self.state_label())
                    .style(Style::default().fg(Color::Red))
                    .wrap(Wrap { trim: false }),
                body,
            );
            frame.render_widget(Paragraph::new("r: refresh | q: quit"), footer);
            return;
        }
        let narrow = area.width < 48;
        // A ready comparison needs no permanent title or status row.
        // Keep transient write results and stale/read states visible.
        let show_status = self.busy.is_some()
            || self.notice.is_some()
            || !self.has_snapshot
            || self.must_refresh;
        let show_details = narrow && (!show_status || area.height > MIN_HEIGHT);
        let [status, table_area, details, footer] = Layout::vertical([
            Constraint::Length(if show_status { 1 } else { 0 }),
            Constraint::Min(2),
            Constraint::Length(if show_details { 2 } else { 0 }),
            Constraint::Length(1),
        ])
        .areas(area);
        let filter = if self.differences_only { "Diff" } else { "All" };
        if show_status {
            let color = if self.busy.is_some() || self.must_refresh {
                Color::Yellow
            } else {
                Color::Green
            };
            let label = self.state_label().replace('\n', " | ");
            frame.render_widget(
                Paragraph::new(label).style(Style::default().fg(color)),
                status,
            );
        }
        let rows: Vec<_> = self
            .entries()
            .iter()
            .map(|entry| {
                let short_status = match entry.status {
                    Status::Same => "=",
                    Status::Different => "!",
                    Status::TypeMismatch => "T",
                    Status::FileOnly => "F",
                    Status::LiveOnly => "R",
                };
                let mut cells = vec![
                    Cell::from(entry.name.escape_debug().to_string()),
                    Cell::from(if narrow {
                        short_status
                    } else {
                        entry.status.label()
                    })
                    .style(status_style(entry.status)),
                ];
                if !narrow {
                    cells.push(Cell::from(types(entry)).style(Style::default().fg(Color::Cyan)));
                }
                cells.extend([
                    Cell::from(value(entry.file.as_ref()).to_owned()),
                    Cell::from(value(entry.live.as_ref()).to_owned()),
                ]);
                Row::new(cells)
            })
            .collect();
        let (headers, widths) = if narrow {
            (
                vec!["Parameter", "S", "File", "Live"],
                vec![
                    Constraint::Percentage(38),
                    Constraint::Length(1),
                    Constraint::Fill(1),
                    Constraint::Fill(1),
                ],
            )
        } else {
            (
                vec!["Parameter", "Status", "Type", "File YAML", "Live ROS"],
                vec![
                    Constraint::Percentage(25),
                    Constraint::Percentage(18),
                    Constraint::Percentage(19),
                    Constraint::Percentage(19),
                    Constraint::Percentage(19),
                ],
            )
        };
        let table = Table::new(rows, widths)
            .header(Row::new(headers).style(Style::default().add_modifier(Modifier::BOLD)))
            .row_highlight_style(Style::default().add_modifier(Modifier::BOLD))
            .highlight_symbol("> ");
        frame.render_stateful_widget(table, table_area, &mut self.selection);
        if show_details {
            if let Some(entry) = self
                .selection
                .selected()
                .and_then(|index| self.entries().get(index).copied())
            {
                let text = Text::from(vec![
                    Line::raw(format!(
                        "F: {} {}",
                        kind(entry.file.as_ref()),
                        value(entry.file.as_ref())
                    )),
                    Line::raw(format!(
                        "R: {} {}",
                        kind(entry.live.as_ref()),
                        value(entry.live.as_ref())
                    )),
                ]);
                frame.render_widget(Paragraph::new(text), details);
            }
        }
        let controls = if self.busy.is_some() {
            "Reading; wait | q: quit".into()
        } else if self.must_refresh || !self.has_snapshot {
            "r: refresh | q: quit".into()
        } else if narrow {
            format!("a: apply s: save j/k d:{filter} r q")
        } else {
            format!("a: apply s: save j/k:row d:{filter} r:read q:quit")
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
        // Keep the sync workflow on one screen until the final comparison
        // is ready. In particular, never flash pre-write rows after success.
        if let Some(job @ (Job::Prepare(_) | Job::Execute | Job::RefreshAfterWrite)) = self.busy {
            let short = area.height < 8;
            let [title, body, footer] = Layout::vertical([
                Constraint::Length(if short { 1 } else { 2 }),
                Constraint::Min(if short { 2 } else { 3 }),
                Constraint::Length(if short { 1 } else { 2 }),
            ])
            .areas(area);
            let (heading, style, hint) = match job {
                Job::Prepare(direction) => (
                    format!("PREPARE: {}", direction.label()),
                    direction_style(direction),
                    "Reading a fresh plan; no write | q: quit",
                ),
                Job::Execute => (
                    "SYNC IN PROGRESS".into(),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                    "Wait for the result; cannot cancel",
                ),
                Job::RefreshAfterWrite => (
                    "SYNC COMPLETE".into(),
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                    "Reading updated values | q: quit",
                ),
                Job::Refresh => unreachable!(),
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
        if let Some(preview) = &self.preview {
            self.can_confirm = true;
            let short = area.height < 8;
            let [title, body, footer] = Layout::vertical([
                Constraint::Length(if short { 1 } else { 2 }),
                Constraint::Min(if short { 2 } else { 3 }),
                Constraint::Length(if short { 1 } else { 2 }),
            ])
            .areas(area);
            let heading = if short {
                let action = match preview.plan.direction() {
                    Direction::Apply => "Apply",
                    Direction::Save => "Save",
                };
                format!("CONFIRM: {action}: {} item(s)", preview.plan.count())
            } else {
                format!(
                    "CONFIRM: {}\n{} parameter(s); entire plan",
                    preview.plan.direction().label(),
                    preview.plan.count()
                )
            };
            frame.render_widget(
                Paragraph::new(heading).style(direction_style(preview.plan.direction())),
                title,
            );
            let message = Paragraph::new(preview_text(preview.plan.description()))
                .wrap(Wrap { trim: false })
                .scroll((preview.scroll, 0));
            frame.render_widget(
                if short {
                    message
                } else {
                    message.block(Block::bordered().title("Before / After"))
                },
                body,
            );
            if short {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            "y:write",
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" n/Esc:cancel j/k:scroll"),
                    ])),
                    footer,
                );
                return;
            }
            frame.render_widget(
                Paragraph::new(Text::from(vec![
                    Line::from(vec![
                        Span::styled(
                            "y: confirm write",
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::raw(" | n/Esc: cancel"),
                    ]),
                    Line::raw("j/k or arrows: scroll plan"),
                ])),
                footer,
            );
            return;
        }
        if area.height < 14 || area.width < 48 {
            self.render_compact(frame);
            return;
        }
        let [title, status, table_area, details, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(3),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(Text::from(vec![
                Line::styled(
                    "anbai | MANUAL SYNC",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Line::raw(format!("{path:?}  <->  {target}")),
            ])),
            title,
        );
        let state_color = if self.error.is_some() {
            Color::Red
        } else if self.busy.is_some() {
            Color::Yellow
        } else {
            Color::Green
        };
        frame.render_widget(
            Paragraph::new(self.state_label())
                .style(Style::default().fg(state_color))
                .wrap(Wrap { trim: false }),
            status,
        );

        // Copy the compact UI strings into the table so selection may mutate
        // while Ratatui lays out the visible rows. These are not edit plans.
        let rows: Vec<_> = self
            .entries()
            .iter()
            .map(|entry| {
                Row::new([
                    Cell::from(entry.name.escape_debug().to_string()),
                    Cell::from(entry.status.label()).style(status_style(entry.status)),
                    Cell::from(types(entry)).style(Style::default().fg(Color::Cyan)),
                    Cell::from(value(entry.file.as_ref()).to_owned()),
                    Cell::from(value(entry.live.as_ref()).to_owned()),
                ])
            })
            .collect();
        let table = Table::new(
            rows,
            [
                Constraint::Percentage(25),
                Constraint::Percentage(18),
                Constraint::Percentage(19),
                Constraint::Percentage(19),
                Constraint::Percentage(19),
            ],
        )
        .header(
            Row::new(["Parameter", "Status", "Type", "File YAML", "Live ROS"])
                .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .block(
            Block::bordered().title(Span::styled(
                if self.differences_only {
                    "Differences only"
                } else {
                    "All parameters"
                },
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
        )
        .row_highlight_style(Style::default().add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
        frame.render_stateful_widget(table, table_area, &mut self.selection);

        let entries = self.entries();
        if let Some(entry) = self
            .selection
            .selected()
            .and_then(|index| entries.get(index))
        {
            frame.render_widget(
                Paragraph::new(selected_details(entry)).wrap(Wrap { trim: false }),
                details,
            );
        } else if self.has_snapshot && entries.is_empty() {
            let message = if self.differences_only {
                "No differences"
            } else {
                "No parameters"
            };
            frame.render_widget(Paragraph::new(message), details);
        }
        let controls = if self.busy == Some(Job::Execute) {
            "Write in progress; wait for result"
        } else if self.busy.is_some() {
            "Reading; wait for the snapshot | q/Ctrl-C: quit"
        } else if self.must_refresh || self.error.is_some() || !self.has_snapshot {
            "r: refresh before writing | q/Ctrl-C: quit"
        } else {
            "a: Apply File -> ROS | s: Save ROS -> File\nj/k: select | d: differences | r: refresh | q: quit"
        };
        if self.busy.is_none() && !self.must_refresh && self.error.is_none() && self.has_snapshot {
            frame.render_widget(
                Paragraph::new(Text::from(vec![
                    Line::from(vec![
                        Span::styled("a: Apply File -> ROS", direction_style(Direction::Apply)),
                        Span::raw(" | "),
                        Span::styled("s: Save ROS -> File", direction_style(Direction::Save)),
                    ]),
                    Line::raw("j/k: select | d: differences | r: refresh | q: quit"),
                ])),
                footer,
            );
        } else {
            frame.render_widget(Paragraph::new(controls), footer);
        }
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

pub(super) fn run(path: &Path, target: &str) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("TUI requires a terminal".into());
    }
    let mut app = App::new();
    let mut pending = None;
    let result: io::Result<()> = ratatui::run(|terminal| {
        start_work(&mut app, &mut pending, Job::Refresh, path, target, None);
        loop {
            if poll_work(&mut app, &mut pending) == Some(Job::Execute) && app.error.is_none() {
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
                        Action::Quit => return Ok(()),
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
    fn no_write_shortcut_without_snapshot_or_while_busy() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::None);
        app.finish_refresh(Ok(vec![entry("a", Status::Different)]));
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply));
        assert!(app.handle(key(KeyCode::Char('s'))) == Action::Prepare(Direction::Save));
        assert!(app.handle(key(KeyCode::Char('y'))) == Action::None);
        app.busy = Some(Job::Execute);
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
        let status1 = lines[y1].find("different").unwrap();
        let status2 = lines[y2].find("type_mismatch").unwrap();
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
        assert!(!screen.contains("different"));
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
        for direction in [Direction::Apply, Direction::Save] {
            app.busy = Some(Job::Prepare(direction));
            let screen = display(&mut app, 100, 24);
            assert!(screen.contains("PREPARE:"));
            assert!(screen.contains("Preparing"));
            assert!(!screen.contains("old_gain"));
            assert!(!app.can_confirm);
            assert!(app.handle(key(KeyCode::Char('y'))) == Action::None);
            assert!(app.handle(key(KeyCode::Char('q'))) == Action::Quit);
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
        assert!(screen.contains("Snapshot ready"));
        assert!(!screen.contains("old_gain"));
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
        for label in [
            "MANUAL SYNC",
            "File YAML",
            "Live ROS",
            "enabled",
            "gain",
            "type_mismatch",
            "file_only",
            "live_only",
        ] {
            assert!(screen.contains(label), "{screen}");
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
        assert!(narrow_short.contains("F: double"));
        assert!(narrow_short.contains("a: apply"));
        assert!(!narrow_short.contains("terminal too small"));
        let minimal = display(&mut app, 32, 5);
        assert!(
            minimal.lines().next().unwrap().contains("Parameter"),
            "{minimal}"
        );
        assert!(minimal.contains(app.selected_name().unwrap().as_str()));
        assert!(minimal.contains("F: double"));
        assert!(minimal.contains("a: apply"));
        assert!(!minimal.contains("anbai |"));
        assert!(!minimal.contains("Snapshot ready"));
        assert!(display(&mut app, 32, 4).contains("terminal too small"));
        app.begin_refresh();
        let busy = display(&mut app, 32, 5);
        assert!(busy.contains("Refreshing"));
        assert!(busy.contains("Reading; wait"));
        assert!(!app.can_confirm);
    }
}
