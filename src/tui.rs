//! Read-only interactive comparison: ROS reads only on initial/manual refresh.

use crate::{Result, compare::{ComparisonRow, Status}, comparison_snapshot};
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
    Quit,
}

struct App {
    rows: Vec<ComparisonRow>,
    differences_only: bool,
    selection: TableState,
    has_snapshot: bool,
    refreshing: bool,
    error: Option<String>,
}

impl App {
    fn new() -> Self {
        Self {
            rows: Vec::new(), differences_only: false, selection: TableState::default(),
            has_snapshot: false, refreshing: false, error: None,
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
        self.refreshing = true;
        self.error = None;
    }

    fn finish_refresh(&mut self, result: Snapshot) {
        self.refreshing = false;
        match result {
            Ok(rows) => {
                let selected = self.selected_name();
                self.rows = rows;
                self.has_snapshot = true;
                self.error = None;
                self.select_name(selected);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn state_label(&self) -> String {
        if self.refreshing {
            return if self.has_snapshot { "Refreshing (previous snapshot shown)" } else { "Refreshing..." }.into();
        }
        if let Some(error) = &self.error {
            let state = if self.has_snapshot { "Error (stale snapshot)" } else { "Error (no snapshot)" };
            // Never pass control characters originating from a remote error to a terminal.
            return format!("{state}: {}", error.escape_debug());
        }
        if self.has_snapshot { "Snapshot ready (r: refresh)".into() } else { "No snapshot".into() }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if key.kind != KeyEventKind::Press && key.kind != KeyEventKind::Repeat {
            return Action::None;
        }
        if key.code == KeyCode::Char('q') || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)) {
            return Action::Quit;
        }
        let count = self.entries().len();
        let index = self.selection.selected().unwrap_or(0);
        match key.code {
            KeyCode::Down | KeyCode::Char('j') =>
                self.selection.select((count > 0).then_some((index + 1).min(count.saturating_sub(1)))),
            KeyCode::Up | KeyCode::Char('k') =>
                self.selection.select((count > 0).then_some(index.saturating_sub(1))),
            KeyCode::Char('d') if key.kind == KeyEventKind::Press => self.toggle_filter(),
            KeyCode::Char('r') if key.kind == KeyEventKind::Press && !self.refreshing => return Action::Refresh,
            _ => {}
        }
        Action::None
    }

    fn render(&mut self, frame: &mut Frame, target: &str, path: &Path) {
        let area = frame.area();
        if area.width < 48 || area.height < 12 {
            frame.render_widget(Paragraph::new("READ-ONLY\nterminal too small\nq: quit"), area);
            return;
        }
        let [title, status, table_area, details, footer] = Layout::vertical([
            Constraint::Length(2), Constraint::Length(2), Constraint::Min(3),
            Constraint::Length(3), Constraint::Length(1),
        ]).areas(area);
        frame.render_widget(Paragraph::new(format!("anbai | READ-ONLY\n{path:?}  <->  {target}")), title);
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
        frame.render_widget(Paragraph::new("j/k or arrows: select | d: differences | r: refresh | q/Ctrl-C: quit"), footer);
    }
}

struct Refresh {
    receiver: Receiver<Snapshot>,
    worker: JoinHandle<()>,
}

fn start_refresh(app: &mut App, pending: &mut Option<Refresh>, path: &Path, target: &str) {
    if pending.is_some() { return; }
    app.begin_refresh();
    let path = path.to_owned();
    let target = target.to_owned();
    let (sender, receiver) = mpsc::channel();
    match thread::Builder::new().name("anbai-tui-read".into()).spawn(move || {
        let snapshot = comparison_snapshot(&path, &target).map_err(|error| error.to_string());
        let _ = sender.send(snapshot);
    }) {
        Ok(worker) => *pending = Some(Refresh { receiver, worker }),
        Err(error) => app.finish_refresh(Err(error.to_string())),
    }
}

fn poll_refresh(app: &mut App, pending: &mut Option<Refresh>) -> bool {
    let Some(refresh) = pending.as_ref() else { return false; };
    let result = match refresh.receiver.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => Err("refresh worker disconnected".into()),
    };
    if let Some(refresh) = pending.take() {
        if refresh.worker.join().is_err() {
            app.finish_refresh(Err("refresh worker panicked".into()));
            return true;
        }
    }
    app.finish_refresh(result);
    true
}

pub(super) fn run(path: &Path, target: &str) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("TUI requires a terminal".into());
    }
    let mut app = App::new();
    let mut pending = None;
    let result: io::Result<()> = ratatui::run(|terminal| {
        start_refresh(&mut app, &mut pending, path, target);
        loop {
            if poll_refresh(&mut app, &mut pending) {
                // Redraw in case a native ROS diagnostic was printed while reading.
                terminal.clear()?;
            }
            terminal.draw(|frame| app.render(frame, target, path))?;
            if event::poll(Duration::from_millis(100))? {
                if let Event::Key(key) = event::read()? {
                    match app.handle(key) {
                        Action::Quit => return Ok(()),
                        Action::Refresh => start_refresh(&mut app, &mut pending, path, target),
                        Action::None => {}
                    }
                }
            }
        }
    });
    // Ratatui restores the terminal before joining any bounded in-flight read.
    if let Some(refresh) = pending {
        let _ = refresh.worker.join();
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
        for label in ["READ-ONLY", "File YAML", "Live ROS", "enabled", "gain", "type_mismatch", "file_only", "live_only"] {
            assert!(screen.contains(label), "{screen}");
        }
        app.toggle_filter();
        assert!(!display(&mut app, 100, 24).contains("enabled"));
        assert!(display(&mut app, 30, 8).contains("terminal too small"));
    }
}
