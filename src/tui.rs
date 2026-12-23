//! Interactive typed comparison with explicit, one-shot apply/save confirmation.

use crate::{Result, compare::{ComparisonRow, Status}, comparison_snapshot, write::{Direction, Plan}};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::{Color, Style},
    widgets::{Block, Cell, Paragraph, Row, Table, TableState, Wrap},
};
use std::{
    io::{self, IsTerminal},
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread::{self, JoinHandle},
    time::Duration,
};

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
enum Job { Refresh, Prepare(Direction), Execute }

struct Preview {
    plan: Plan,
    scroll: u16,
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
            rows: Vec::new(), differences_only: false, selection: TableState::default(),
            has_snapshot: false, busy: None, preview: None, error: None,
            notice: None, must_refresh: false, can_confirm: false,
        }
    }

    fn entries(&self) -> Vec<&ComparisonRow> {
        self.rows.iter().filter(|row| !self.differences_only || row.status != Status::Same).collect()
    }

    fn selected_name(&self) -> Option<String> {
        self.selection.selected().and_then(|index| self.entries().get(index).map(|row| row.name.clone()))
    }

    fn select_name(&mut self, name: Option<String>) {
        let entries = self.entries();
        let selected = name.and_then(|name| entries.iter().position(|row| row.name == name))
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
            Ok(message) => self.notice = Some(format!("{message}; r: refresh")),
            Err(error) => self.error = Some(format!("{error}; r: refresh")),
        }
    }

    fn state_label(&self) -> String {
        match self.busy {
            Some(Job::Refresh) => return if self.has_snapshot { "Refreshing (previous snapshot shown)" } else { "Refreshing..." }.into(),
            Some(Job::Prepare(direction)) => return format!("Preparing {} (read-only)", direction.label()),
            Some(Job::Execute) => return "Write in progress; wait for result (cannot cancel)".into(),
            None => {}
        }
        if let Some(error) = &self.error {
            let state = if self.has_snapshot { "Error (stale snapshot)" } else { "Error (no snapshot)" };
            // Never pass control characters originating from a remote error to a terminal.
            return format!("{state}: {}", error.escape_debug());
        }
        if let Some(notice) = &self.notice {
            return notice.escape_debug().to_string();
        }
        if self.has_snapshot { "Snapshot ready (r: refresh)".into() } else { "No snapshot".into() }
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
        if key.code == KeyCode::Char('q') || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)) {
            return Action::Quit;
        }
        if let Some(preview) = &mut self.preview {
            match key.code {
                KeyCode::Char('y') if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE && self.can_confirm => return Action::Execute,
                KeyCode::Char('n') | KeyCode::Esc if key.kind == KeyEventKind::Press => {
                    self.preview = None;
                    self.can_confirm = false;
                    self.notice = Some("Cancelled; no write".into());
                }
                KeyCode::Down | KeyCode::Char('j') => preview.scroll = preview.scroll.saturating_add(1).min(preview.plan.description().len() as u16),
                KeyCode::Up | KeyCode::Char('k') => preview.scroll = preview.scroll.saturating_sub(1),
                _ => {}
            }
            return Action::None;
        }
        let count = self.entries().len();
        let index = self.selection.selected().unwrap_or(0);
        match key.code {
            KeyCode::Down | KeyCode::Char('j') =>
                self.selection.select((count > 0).then_some((index + 1).min(count.saturating_sub(1)))),
            KeyCode::Up | KeyCode::Char('k') =>
                self.selection.select((count > 0).then_some(index.saturating_sub(1))),
            KeyCode::Char('d') if key.kind == KeyEventKind::Press => self.toggle_filter(),
            KeyCode::Char('r') if key.kind == KeyEventKind::Press && self.busy.is_none() => return Action::Refresh,
            KeyCode::Char('a') | KeyCode::Char('s')
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE && self.busy.is_none()
                    && self.has_snapshot && !self.must_refresh && self.error.is_none() =>
            {
                return Action::Prepare(if key.code == KeyCode::Char('a') { Direction::Apply } else { Direction::Save });
            }
            _ => {}
        }
        Action::None
    }

    fn render(&mut self, frame: &mut Frame, target: &str, path: &Path) {
        let area = frame.area();
        self.can_confirm = false;
        if area.width < 48 || area.height < 14 {
            frame.render_widget(Paragraph::new("terminal too small\nResize; confirmation disabled\nq: quit (except during write)"), area);
            return;
        }
        if let Some(preview) = &self.preview {
            self.can_confirm = true;
            let [title, body, footer] = Layout::vertical([
                Constraint::Length(2), Constraint::Min(3), Constraint::Length(2),
            ]).areas(area);
            frame.render_widget(Paragraph::new(format!("CONFIRM: {}\n{} parameter(s); entire plan", preview.plan.direction().label(), preview.plan.count())), title);
            frame.render_widget(Paragraph::new(preview.plan.description())
                .block(Block::bordered().title("Before / After"))
                .wrap(Wrap { trim: false })
                .scroll((preview.scroll, 0)), body);
            frame.render_widget(Paragraph::new("y: confirm write | n/Esc: cancel\nj/k or arrows: scroll plan"), footer);
            return;
        }
        let [title, status, table_area, details, footer] = Layout::vertical([
            Constraint::Length(2), Constraint::Length(3), Constraint::Min(3),
            Constraint::Length(3), Constraint::Length(2),
        ]).areas(area);
        frame.render_widget(Paragraph::new(format!("anbai | MANUAL SYNC\n{path:?}  <->  {target}")), title);
        frame.render_widget(Paragraph::new(self.state_label()).wrap(Wrap { trim: false }), status);

        // Clone the compact UI strings into the table so selection may mutate
        // while Ratatui lays out the visible rows. These are not edit plans.
        let rows: Vec<_> = self.entries().iter().map(|entry| Row::new([
            Cell::from(entry.name.escape_debug().to_string()),
            Cell::from(entry.status.label()),
            Cell::from(entry.file.clone()),
            Cell::from(entry.live.clone()),
        ])).collect();
        let table = Table::new(rows, [
            Constraint::Percentage(24), Constraint::Percentage(20),
            Constraint::Percentage(28), Constraint::Percentage(28),
        ]).header(Row::new(["Parameter", "Status", "File YAML", "Live ROS"]))
          .block(Block::bordered().title(if self.differences_only { "Differences only" } else { "All parameters" }))
          .row_highlight_style(Style::default().fg(Color::Black).bg(Color::Yellow))
          .highlight_symbol("> ");
        frame.render_stateful_widget(table, table_area, &mut self.selection);

        let entries = self.entries();
        if let Some(entry) = self.selection.selected().and_then(|index| entries.get(index)) {
            frame.render_widget(Paragraph::new(format!("{}: {}\nFile: {}\nLive: {}",
                entry.name.escape_debug(), entry.status.label(), entry.file, entry.live,
            )).wrap(Wrap { trim: false }), details);
        } else if self.has_snapshot && entries.is_empty() {
            let message = if self.differences_only { "No differences" } else { "No parameters" };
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
        frame.render_widget(Paragraph::new(controls), footer);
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
            Job::Refresh => Self::Refreshed(Err(error)),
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

fn start_work(app: &mut App, pending: &mut Option<Worker>, job: Job, path: &Path, target: &str, plan: Option<Plan>) {
    if pending.is_some() { return; }
    app.notice = None;
    app.error = None;
    if job == Job::Refresh { app.begin_refresh(); } else { app.busy = Some(job); }
    let path = path.to_owned();
    let target = target.to_owned();
    let (sender, receiver) = mpsc::channel();
    match thread::Builder::new().name("anbai-tui-worker".into()).spawn(move || {
        let output = match job {
            Job::Refresh => Output::Refreshed(comparison_snapshot(&path, &target).map_err(|e| e.to_string())),
            Job::Prepare(direction) => Output::Prepared(Plan::prepare(&path, &target, direction).map_err(|e| e.to_string())),
            Job::Execute => Output::Executed(plan.ok_or_else(|| "missing confirmed plan".to_owned())
                .and_then(|plan| plan.execute().map_err(|e| e.to_string()))),
        };
        let _ = sender.send(output);
    }) {
        Ok(thread) => *pending = Some(Worker { job, receiver, thread }),
        Err(error) => finish(app, Output::failure(job, format!("worker not started: {error}; no write attempted"))),
    }
}

fn worker_failure(job: Job) -> Output {
    let message = if job == Job::Execute { "write outcome unknown: worker disconnected or panicked; compare before retrying" } else { "read worker disconnected or panicked" };
    Output::failure(job, message.into())
}

fn poll_work(app: &mut App, pending: &mut Option<Worker>) -> bool {
    let Some(worker) = pending.as_ref() else { return false; };
    let output = match worker.receiver.try_recv() {
        Ok(output) => output,
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => worker_failure(worker.job),
    };
    if let Some(worker) = pending.take() {
        if worker.thread.join().is_err() {
            finish(app, worker_failure(worker.job));
            return true;
        }
    }
    finish(app, output);
    true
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
            if poll_work(&mut app, &mut pending) {
                terminal.clear()?;
            }
            terminal.draw(|frame| app.render(frame, target, path))?;
            if event::poll(Duration::from_millis(100))? {
                if let Event::Key(key) = event::read()? {
                    let size = terminal.size()?;
                    if size.width < 48 || size.height < 14 { app.can_confirm = false; }
                    match app.handle(key) {
                        Action::Quit => return Ok(()),
                        Action::Refresh => start_work(&mut app, &mut pending, Job::Refresh, path, target, None),
                        Action::Prepare(direction) => start_work(&mut app, &mut pending, Job::Prepare(direction), path, target, None),
                        Action::Execute => {
                            if let Some(preview) = app.preview.take() {
                                app.can_confirm = false;
                                start_work(&mut app, &mut pending, Job::Execute, path, target, Some(preview.plan));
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
                    Ok(Output::Executed(Ok(message))) | Ok(Output::Executed(Err(message))) => message,
                    _ => "write outcome unknown; compare before retrying".into(),
                }
            } else { "write outcome unknown; compare before retrying".into() };
            return Err(format!("terminal stopped during write: {message}; compare before retrying").into());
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
        ComparisonRow { name: name.into(), status, file: "double:1.0".into(), live: "double:2.0".into() }
    }

    fn display(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.render(frame, "/robot/controller", Path::new("robot.yaml"))).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height).map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn filtering_and_refresh_preserve_selected_identity() {
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("a", Status::Same), entry("b", Status::Different)]));
        app.handle(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.toggle_filter();
        assert_eq!(app.selected_name().as_deref(), Some("b"));
        app.begin_refresh();
        assert!(app.state_label().contains("previous snapshot"));
        assert!(app.handle(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)) == Action::None);
        app.finish_refresh(Ok(vec![entry("aa", Status::FileOnly), entry("b", Status::Different)]));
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
    fn render_all_states_and_narrow_screen() {
        let mut app = App::new();
        app.begin_refresh();
        assert!(display(&mut app, 100, 24).contains("Refreshing"));
        app.finish_refresh(Ok(vec![
            entry("enabled", Status::Same), entry("gain", Status::Different),
            entry("label", Status::TypeMismatch), entry("limit", Status::FileOnly),
            entry("use_sim_time", Status::LiveOnly),
        ]));
        let screen = display(&mut app, 100, 24);
        for label in ["MANUAL SYNC", "File YAML", "Live ROS", "enabled", "gain", "type_mismatch", "file_only", "live_only"] {
            assert!(screen.contains(label), "{screen}");
        }
        app.toggle_filter();
        assert!(!display(&mut app, 100, 24).contains("enabled"));
        assert!(display(&mut app, 30, 8).contains("terminal too small"));
    }
}
