//! Interactive typed comparison with explicit, one-shot apply/save confirmation.

use crate::{
    Result,
    compare::{ComparisonRow, Field, Status},
    comparison_snapshot, preview,
    write::{Direction, ModeChanged, Plan, Scope},
};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{
        Block, BorderType, Cell, Clear, List, ListItem, ListState, Paragraph, Row, Table,
        TableState, Wrap,
    },
};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, IsTerminal, Write},
    path::{self, Path, PathBuf},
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
    EditParameter(String),
    Shell(String),
    Prepare(Direction, Scope),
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
    Detail {
        row: usize,
        scroll: PanelScroll,
        prefer_columns: bool,
    },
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
const FIND_COLOR: Color = Color::LightCyan;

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
            Direction::Save | Direction::SaveShared => FILE_COLOR,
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
        Direction::SaveShared => ("Shared Save", " <- "),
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

fn shortcut_line(
    width: u16,
    differences_only: bool,
    navigation: bool,
    effective: bool,
) -> Line<'static> {
    let wide = width >= 70;
    let separator = if wide { " | " } else { " " };
    let filter = if differences_only {
        "d: Diff"
    } else {
        "d: All"
    };
    let mut items = vec![
        ("a: apply", direction_style(Direction::Apply)),
        ("s: save", direction_style(Direction::Save)),
        (if wide { "e: edit" } else { "e" }, Style::default()),
    ];
    if navigation {
        items.push((
            if wide { "1/2/3: panel" } else { "1/2/3" },
            Style::default(),
        ));
        items.push(("Tab", Style::default()));
    }
    items.extend([
        (filter, Style::default()),
        (if wide { "/: find n/N" } else { "/" }, Style::default()),
        (if wide { "r: refresh" } else { "r" }, Style::default()),
        (if wide { "q: quit" } else { "q" }, Style::default()),
        (if wide { "?: help" } else { "?" }, Style::default()),
        (": shell", Style::default()),
        ("Enter: detail", Style::default()),
        ("j/k: select", Style::default()),
    ]);
    // On the smallest screens, keep navigation, quit and help available.
    if !wide {
        if navigation {
            items = vec![
                ("a: apply", direction_style(Direction::Apply)),
                ("s: save", direction_style(Direction::Save)),
                ("1/2/3", Style::default()),
                ("Tab", Style::default()),
                ("/", Style::default()),
                ("q", Style::default()),
                ("?", Style::default()),
            ];
        } else {
            items = vec![
                ("a: apply", direction_style(Direction::Apply)),
                ("s: save", direction_style(Direction::Save)),
                (filter, Style::default()),
                ("/", Style::default()),
                ("q", Style::default()),
                ("?", Style::default()),
            ];
            if width >= 36 {
                items.insert(4, ("r", Style::default()));
            }
        }
    }
    if effective {
        items.insert(
            2,
            (
                if wide { "S: save all" } else { "S: all" },
                direction_style(Direction::SaveShared),
            ),
        );
        items.insert(0, ("Node only", Style::default().fg(Color::Yellow)));
    }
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

// Keep the end of the editable find query visible on narrow terminals.
fn query_suffix(query: &str, width: u16) -> String {
    if width == 0 {
        return String::new();
    }
    let escaped = query.escape_debug().to_string();
    if Line::raw(escaped.as_str()).width() <= usize::from(width) {
        return escaped;
    }
    let mut start = escaped.len();
    for (index, _) in escaped.char_indices().rev() {
        if Line::raw(&escaped[index..]).width() + 1 > usize::from(width) {
            break;
        }
        start = index;
    }
    format!("…{}", &escaped[start..])
}

fn preview_text(description: &str) -> Text<'_> {
    Text::from(
        description
            .lines()
            .map(|line| {
                let style = if line.starts_with("Warning:")
                    || line.starts_with("Skipped shared parameters")
                {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if line.starts_with('/') && line.ends_with("  [shared]") {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else if line.starts_with('/') {
                    Style::default().fg(FILE_COLOR).add_modifier(Modifier::BOLD)
                } else if line.starts_with("  Before:") {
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

struct Search {
    previous_query: String,
    previous_selection: Option<String>,
}

const SHELL_INPUT_LIMIT: usize = 4096;

#[derive(Default)]
struct ShellInput {
    chars: Vec<char>,
    cursor: usize,
}

impl ShellInput {
    fn insert(&mut self, text: &str) {
        // Bracketed paste is data, not keystrokes. Reject multiline/control
        // input instead of silently executing or changing its meaning.
        if text.chars().any(char::is_control)
            || self.chars.len().saturating_add(text.chars().count()) > SHELL_INPUT_LIMIT
        {
            return;
        }
        let count = text.chars().count();
        drop(self.chars.splice(self.cursor..self.cursor, text.chars()));
        self.cursor += count;
    }

    fn text(&self) -> String {
        self.chars.iter().collect()
    }
}

struct App {
    rows: Vec<ComparisonRow>,
    differences_only: bool,
    query: String,
    search: Option<Search>,
    shell: Option<ShellInput>,
    selection: TableState,
    has_snapshot: bool,
    effective: bool,
    busy: Option<Job>,
    preview: Option<Preview>,
    panel: Option<ReadOnlyPanel>,
    pending_detail: Option<ReadOnlyPanel>,
    error: Option<String>,
    notice: Option<String>,
    must_refresh: bool,
    can_confirm: bool,
    show_target: bool,
    parameter_focus: bool,
    parameter_rows: Rect,
}

impl App {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            differences_only: false,
            query: String::new(),
            search: None,
            shell: None,
            selection: TableState::default(),
            has_snapshot: false,
            effective: false,
            busy: None,
            preview: None,
            panel: None,
            pending_detail: None,
            error: None,
            notice: None,
            must_refresh: false,
            can_confirm: false,
            show_target: false,
            parameter_focus: true,
            parameter_rows: Rect::default(),
        }
    }

    fn visible_entries(&self) -> impl Iterator<Item = (usize, &ComparisonRow)> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !self.differences_only || row.status != Status::Same)
    }

    fn entries(&self) -> Vec<&ComparisonRow> {
        self.visible_entries().map(|(_, row)| row).collect()
    }

    fn matching_indices(&self) -> Vec<usize> {
        if self.query.is_empty() {
            return Vec::new();
        }
        let query = self.query.to_lowercase();
        self.entries()
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.name.to_lowercase().contains(&query).then_some(index))
            .collect()
    }

    // Search moves the cursor only. Explicit difference filtering is independent.
    fn jump_match(&mut self, forward: bool, include_current: bool) {
        let matches = self.matching_indices();
        let current = self.selection.selected();
        let target = if forward {
            matches
                .iter()
                .copied()
                .find(|&index| {
                    current.is_none_or(|current| {
                        index > current || (include_current && index == current)
                    })
                })
                .or_else(|| matches.first().copied())
        } else {
            matches
                .iter()
                .rev()
                .copied()
                .find(|&index| current.is_none_or(|current| index < current))
                .or_else(|| matches.last().copied())
        };
        if let Some(target) = target {
            self.selection.select(Some(target));
        }
    }

    fn begin_search(&mut self) {
        self.search = Some(Search {
            previous_query: self.query.clone(),
            previous_selection: self.selected_name(),
        });
    }

    fn handle_search(&mut self, key: KeyEvent) -> Action {
        let normal = key.modifiers == KeyModifiers::NONE;
        let press = key.kind == KeyEventKind::Press;
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Action::Quit;
            }
            KeyCode::Esc if normal && press => {
                if let Some(search) = self.search.take() {
                    self.query = search.previous_query;
                    self.select_name(search.previous_selection);
                }
                return Action::None;
            }
            KeyCode::Enter if normal && press => {
                self.search = None;
                return Action::None;
            }
            KeyCode::Backspace if normal => {
                self.query.pop();
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.query.clear();
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && (normal || key.modifiers == KeyModifiers::SHIFT)
                    && self.query.chars().count() < 128 =>
            {
                self.query.push(ch);
            }
            _ => return Action::None,
        }
        self.jump_match(true, true);
        Action::None
    }

    fn handle_shell(&mut self, key: KeyEvent) -> Action {
        let Some(input) = &mut self.shell else {
            return Action::None;
        };
        let normal = key.modifiers == KeyModifiers::NONE;
        let press = key.kind == KeyEventKind::Press;
        match key.code {
            KeyCode::Esc if normal && press => self.shell = None,
            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => self.shell = None,
            KeyCode::Enter if normal && press => {
                let command = input.text();
                self.shell = None;
                if !command.trim().is_empty() {
                    self.panel = None;
                    self.can_confirm = false;
                    self.must_refresh = true;
                    return Action::Shell(command);
                }
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                input.chars.clear();
                input.cursor = 0;
            }
            KeyCode::Left if normal => input.cursor = input.cursor.saturating_sub(1),
            KeyCode::Right if normal => input.cursor = (input.cursor + 1).min(input.chars.len()),
            KeyCode::Home if normal => input.cursor = 0,
            KeyCode::End if normal => input.cursor = input.chars.len(),
            KeyCode::Backspace if normal && input.cursor > 0 => {
                input.cursor -= 1;
                input.chars.remove(input.cursor);
            }
            KeyCode::Delete if normal && input.cursor < input.chars.len() => {
                input.chars.remove(input.cursor);
            }
            KeyCode::Char(ch) if normal || key.modifiers == KeyModifiers::SHIFT => {
                input.insert(&ch.to_string());
            }
            _ => {}
        }
        Action::None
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

    fn finish_prepare(&mut self, result: Prepared) {
        self.busy = None;
        match result {
            Ok((plan, rows)) => {
                // The prepared snapshot can reorder or remove rows. Restore a
                // detail by name, never by an index into the previous snapshot.
                let detail = match self.pending_detail.take() {
                    Some(ReadOnlyPanel::Detail {
                        row,
                        scroll,
                        prefer_columns,
                    }) => self
                        .rows
                        .get(row)
                        .map(|entry| (entry.name.clone(), scroll, prefer_columns)),
                    _ => None,
                };
                self.finish_refresh(Ok(rows));
                if plan.count() == 0 && plan.skipped_shared() == 0 {
                    self.notice = Some("No changes; no write".into());
                } else {
                    self.panel = detail.and_then(|(name, scroll, prefer_columns)| {
                        self.rows
                            .iter()
                            .position(|row| row.name == name)
                            .map(|row| ReadOnlyPanel::Detail {
                                row,
                                scroll,
                                prefer_columns,
                            })
                    });
                    self.preview = Some(Preview {
                        plan,
                        scroll: PanelScroll::default(),
                    });
                    self.can_confirm = false;
                }
            }
            Err((error, refresh_required)) => {
                self.error = Some(format!("Plan rejected; no write: {error}"));
                self.must_refresh = refresh_required;
                self.panel = self.pending_detail.take();
                if let Some(panel) = &mut self.panel {
                    *panel.scroll_mut() = PanelScroll::default();
                }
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
            let state = if self.has_snapshot && !self.must_refresh {
                "Error"
            } else if self.has_snapshot {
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
        if self.search.is_some() {
            return self.handle_search(key);
        }
        if self.shell.is_some() {
            return self.handle_shell(key);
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
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc
                    if key.kind == KeyEventKind::Press =>
                {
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
        if key.code == KeyCode::Char(':')
            && key.kind == KeyEventKind::Press
            && (key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT)
        {
            self.shell = Some(ShellInput::default());
            return Action::None;
        }
        let help_key = key.code == KeyCode::Char('?')
            && key.kind == KeyEventKind::Press
            && (key.modifiers == KeyModifiers::NONE || key.modifiers == KeyModifiers::SHIFT);
        if let Some(panel) = &mut self.panel {
            if self.error.is_some()
                && matches!(panel, ReadOnlyPanel::Detail { .. })
                && key.code == KeyCode::Char('r')
                && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
            {
                self.panel = None;
                return Action::Refresh;
            }
            if key.code == KeyCode::Char('e')
                && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && let ReadOnlyPanel::Detail { row, .. } = panel
            {
                let name = self.rows[*row].name.clone();
                // The old detail row cannot survive a refreshed snapshot.
                self.panel = None;
                return Action::EditParameter(name);
            }
            if key.code == KeyCode::Char('s')
                && self.effective
                && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && self.has_snapshot
                && !self.must_refresh
                && let ReadOnlyPanel::Detail { row, .. } = panel
                && self.rows[*row].status == Status::Different
                && let Some(selector) = &self.rows[*row].origin
                && !crate::valid_fqn(selector)
            {
                let scope = Scope::SharedParameter {
                    name: self.rows[*row].name.clone(),
                    selector: selector.clone(),
                };
                self.pending_detail = self.panel.take();
                return Action::Prepare(Direction::SaveShared, scope);
            }
            if matches!(key.code, KeyCode::Char('a') | KeyCode::Char('s'))
                && key.kind == KeyEventKind::Press
                && key.modifiers == KeyModifiers::NONE
                && self.has_snapshot
                && !self.must_refresh
                && let ReadOnlyPanel::Detail { row, .. } = panel
                && self.rows[*row].status == Status::Different
            {
                let direction = if key.code == KeyCode::Char('a') {
                    Direction::Apply
                } else {
                    Direction::Save
                };
                let scope = Scope::Parameter(self.rows[*row].name.clone());
                self.pending_detail = self.panel.take();
                return Action::Prepare(direction, scope);
            }
            let close_key = key.kind == KeyEventKind::Press
                && (key.code == KeyCode::Esc
                    || (matches!(panel, ReadOnlyPanel::Detail { .. })
                        && key.code == KeyCode::Enter
                        && key.modifiers == KeyModifiers::NONE)
                    || (matches!(panel, ReadOnlyPanel::Help(_)) && help_key));
            if close_key {
                self.panel = None;
                if !self.must_refresh {
                    self.error = None;
                }
            } else {
                match key.code {
                    KeyCode::Char('v')
                        if key.kind == KeyEventKind::Press
                            && key.modifiers == KeyModifiers::NONE =>
                    {
                        if let ReadOnlyPanel::Detail {
                            prefer_columns,
                            scroll,
                            ..
                        } = panel
                        {
                            *prefer_columns = !*prefer_columns;
                            *scroll = PanelScroll::default();
                        }
                    }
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
        {
            if let Some(row) = self
                .selection
                .selected()
                .and_then(|index| self.visible_entries().nth(index).map(|(row, _)| row))
            {
                self.panel = Some(ReadOnlyPanel::Detail {
                    row,
                    scroll: PanelScroll::default(),
                    prefer_columns: detail_prefers_columns(&self.rows[row]),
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
            KeyCode::Char('/')
                if key.kind == KeyEventKind::Press && self.has_snapshot && !self.must_refresh =>
            {
                self.begin_search();
            }
            KeyCode::Char('n') | KeyCode::Char('N')
                if (key.modifiers == KeyModifiers::NONE
                    || key.modifiers == KeyModifiers::SHIFT)
                    && self.has_snapshot
                    && !self.must_refresh =>
            {
                self.jump_match(key.code == KeyCode::Char('n'), false);
            }
            KeyCode::Char('r') if key.kind == KeyEventKind::Press && self.busy.is_none() => {
                return Action::Refresh;
            }
            KeyCode::Char('e')
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
            {
                return Action::Edit;
            }
            KeyCode::Char('S')
                if key.kind == KeyEventKind::Press
                    && (key.modifiers == KeyModifiers::SHIFT
                        || key.modifiers == KeyModifiers::NONE)
                    && self.effective
                    && self.has_snapshot
                    && !self.must_refresh =>
            {
                return Action::Prepare(Direction::SaveShared, Scope::SharedAll);
            }
            KeyCode::Char('a') | KeyCode::Char('s')
                if key.kind == KeyEventKind::Press
                    && key.modifiers == KeyModifiers::NONE
                    && self.busy.is_none()
                    && self.has_snapshot
                    && !self.must_refresh =>
            {
                return Action::Prepare(
                    if key.code == KeyCode::Char('a') {
                        Direction::Apply
                    } else {
                        Direction::Save
                    },
                    if self.effective && key.code == KeyCode::Char('s') {
                        Scope::ExactDefinitions
                    } else {
                        Scope::All
                    },
                );
            }
            _ => {}
        }
        Action::None
    }

    fn render_comparison(
        &mut self,
        frame: &mut Frame,
        target: &str,
        path: &Path,
        area: Rect,
        external_footer: Option<Rect>,
    ) {
        self.parameter_rows = Rect::default();
        let narrow = area.width < 48;
        let bordered = !narrow && (area.height >= 10 || external_footer.is_some());
        let area = if (self.show_target || self.effective) && !bordered {
            let [node, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
            frame.render_widget(
                Paragraph::new(format!(
                    "{}{target} | {}",
                    if self.effective { "Node only | " } else { "" },
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .escape_debug()
                ))
                .style(Style::default().fg(LIVE_COLOR)),
                node,
            );
            rest
        } else {
            area
        };
        if self.error.is_some() && (narrow || area.height < 8) {
            let [body, footer] = match external_footer {
                Some(footer) => [area, footer],
                None => Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area),
            };
            frame.render_widget(
                Paragraph::new(self.state_label())
                    .style(Style::default().fg(Color::Red))
                    .wrap(Wrap { trim: false }),
                body,
            );
            frame.render_widget(Paragraph::new(self.recovery_hint()), footer);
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
            Constraint::Length(u16::from(external_footer.is_none())),
        ])
        .areas(area);
        let footer = external_footer.unwrap_or(footer);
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
        let matches = self.matching_indices();
        let rows: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let (symbol, style) = status_marker(entry.status);
                let name_style = if matches.binary_search(&index).is_ok() {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                Row::new([
                    Cell::from(symbol).style(style),
                    Cell::from(entry.name.escape_debug().to_string()).style(name_style),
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
                [
                    "S",
                    "Parameter",
                    "Type",
                    if self.effective { "Eff." } else { "File" },
                    "Live",
                ],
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
                [
                    "S",
                    "Parameter",
                    "Type",
                    if self.effective {
                        "Effective YAML"
                    } else {
                        "File YAML"
                    },
                    "Live ROS",
                ],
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
        let table = Table::new(rows, widths)
            .header(header)
            .row_highlight_style(if self.parameter_focus {
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            })
            .highlight_symbol(if self.parameter_focus { "> " } else { "  " });
        let mut rows_area = table_area;
        if bordered {
            let filter = if self.differences_only {
                "Differences only"
            } else {
                "All parameters"
            };
            let selected = self.selection.selected().map_or(0, |index| index + 1);
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .title_top(padded_title(Line::from(Span::styled(
                    format!(
                        "{}{}{filter} ({}) | {target} <-> {path:?}",
                        if self.show_target { "[3]─" } else { "" },
                        if self.effective { "Node only | " } else { "" },
                        entries.len()
                    ),
                    if self.parameter_focus {
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    },
                ))))
                .title_bottom(bottom_position(format!("{selected} of {}", entries.len())))
                .border_style(if self.show_target && self.parameter_focus {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default()
                });
            rows_area = block.inner(table_area);
            frame.render_widget(block, table_area);
        }
        if (self.search.is_some() || !self.query.is_empty()) && rows_area.height >= 2 {
            let [find_area, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(rows_area);
            let prefix = "Find: /";
            let suffix = if self.query.is_empty() {
                String::new()
            } else {
                format!(
                    " | {} {}",
                    matches.len(),
                    if matches.len() == 1 {
                        "match"
                    } else {
                        "matches"
                    }
                )
            };
            let editing = self.search.is_some();
            let available = find_area.width.saturating_sub(
                (prefix.len() + suffix.len()) as u16 + u16::from(editing && suffix.is_empty()),
            );
            let query = query_suffix(&self.query, available);
            let cursor_offset = prefix.len() + Line::raw(query.as_str()).width();
            let accent = Style::default().fg(FIND_COLOR);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        prefix,
                        if editing {
                            accent.add_modifier(Modifier::BOLD)
                        } else {
                            accent
                        },
                    ),
                    Span::raw(query),
                    Span::styled(
                        suffix,
                        Style::default().fg(if matches.is_empty() && !self.query.is_empty() {
                            Color::Yellow
                        } else {
                            FIND_COLOR
                        }),
                    ),
                ])),
                find_area,
            );
            if editing && cursor_offset < usize::from(find_area.width) {
                frame.set_cursor_position((find_area.x + cursor_offset as u16, find_area.y));
            }
            rows_area = rest;
        }
        // Account for the header and the table's viewport; mouse clicks may
        // select rows but never confirm a write.
        self.parameter_rows = Rect::new(
            rows_area.x,
            rows_area.y.saturating_add(1),
            rows_area.width,
            rows_area.height.saturating_sub(1),
        );
        frame.render_stateful_widget(table, rows_area, &mut self.selection);
        if self.has_snapshot && self.entries().is_empty() && rows_area.height >= 2 {
            let message = if self.differences_only {
                "No differences"
            } else {
                "No parameters"
            };
            let message_area = ratatui::layout::Rect::new(
                rows_area.x + if bordered { 1 } else { 2 },
                rows_area.y + 1,
                rows_area.width.saturating_sub(2),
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
                Job::Prepare(Direction::SaveShared) => "Preparing shared save...",
                Job::Execute | Job::RefreshAfterWrite => unreachable!(),
            };
            Line::from(vec![
                Span::styled(label, Style::default().fg(Color::Yellow)),
                Span::raw(" | q: quit"),
            ])
        } else if self.search.is_some() {
            let hint = if footer.width >= 61 {
                "Enter: keep | Esc: cancel | Ctrl+U: clear | Backspace: delete"
            } else if footer.width >= 37 {
                "Enter: keep Esc: cancel Ctrl+U: clear"
            } else {
                "Enter:OK Esc:cancel Ctrl+U:clear"
            };
            Line::styled(hint, Style::default().fg(FIND_COLOR))
        } else if self.must_refresh || !self.has_snapshot {
            Line::raw(self.recovery_hint())
        } else {
            shortcut_line(
                footer.width,
                self.differences_only,
                self.show_target,
                self.effective,
            )
        };
        frame.render_widget(Paragraph::new(controls), footer);
    }

    fn recovery_hint(&self) -> &'static str {
        "r: refresh | 1/2/3: panel | Tab | q: quit | e: edit | ?: help | : shell"
    }

    fn render(&mut self, frame: &mut Frame, target: &str, path: &Path) {
        let area = frame.area();
        self.can_confirm = false;
        self.parameter_rows = Rect::default();
        if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
            let hint = if self.search.is_some() {
                "Esc: cancel find | Ctrl-C: quit"
            } else {
                "q: quit (except during write)"
            };
            frame.render_widget(
                Paragraph::new(format!(
                    "terminal too small\nResize; confirmation disabled\n{hint}"
                )),
                area,
            );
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
                    message.block(Block::bordered().border_type(BorderType::Rounded))
                },
                body,
            );
            frame.render_widget(Paragraph::new(hint), footer);
            return;
        }

        if let Some(panel) = self.panel.as_mut().or(self.pending_detail.as_mut()) {
            match panel {
                ReadOnlyPanel::Help(scroll) => render_help(frame, scroll, self.effective),
                ReadOnlyPanel::Detail {
                    row,
                    scroll,
                    prefer_columns,
                } => render_detail(
                    frame,
                    &self.rows[*row],
                    *prefer_columns,
                    scroll,
                    self.effective,
                    self.error.as_deref(),
                    self.must_refresh,
                ),
            }
            if let Some(Job::Prepare(direction)) = self.busy {
                let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
                frame.render_widget(Clear, footer);
                frame.render_widget(
                    Paragraph::new(format!("Preparing {}... | q: quit", direction.label()))
                        .style(Style::default().fg(Color::Yellow)),
                    footer,
                );
            }
        } else {
            self.render_comparison(frame, target, path, area, None);
        }
        self.render_preview(frame);
        self.render_shell_prompt(frame);
    }

    fn render_shell_prompt(&self, frame: &mut Frame) {
        let Some(input) = &self.shell else {
            return;
        };
        let screen = frame.area();
        let area = if screen.width >= 48 && screen.height >= 8 {
            let width = (screen.width - 4).min(100);
            Rect::new(
                screen.x + (screen.width - width) / 2,
                screen.y + (screen.height - 5) / 2,
                width,
                5,
            )
        } else {
            screen
        };
        frame
            .buffer_mut()
            .set_style(screen, Style::default().add_modifier(Modifier::DIM));
        frame.render_widget(Clear, area);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title_top(padded_title(Line::raw("Shell command")));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [command, footer] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
        let prefix: String = input.chars[..input.cursor].iter().collect();
        let column = Line::raw(format!(": {prefix}")).width();
        let offset = column.saturating_sub(usize::from(command.width).saturating_sub(1));
        frame.render_widget(
            Paragraph::new(format!(": {}", input.text())).scroll((0, offset as u16)),
            command,
        );
        frame.render_widget(
            Paragraph::new(if footer.width >= 50 {
                "Enter: run | Esc: cancel | Ctrl+U: clear"
            } else {
                "Enter: run | Esc: cancel"
            }),
            footer,
        );
        frame.set_cursor_position((command.x + (column - offset) as u16, command.y));
    }

    fn render_preview(&mut self, frame: &mut Frame) {
        if let Some(preview) = &mut self.preview {
            let screen = frame.area();
            let area = confirmation_area(screen, preview.plan.description());
            // The dialog is the only active surface; retain but dim the
            // comparison or detail behind it. Clear only the dialog cells.
            frame
                .buffer_mut()
                .set_style(screen, Style::default().add_modifier(Modifier::DIM));
            frame.render_widget(Clear, area);
            render_plan(
                frame,
                area,
                preview.plan.direction(),
                preview.plan.count(),
                preview.plan.effective(),
                preview.plan.description(),
                &mut preview.scroll,
            );
            self.can_confirm = preview.plan.count() != 0
                && (preview.plan.direction() != Direction::SaveShared
                    || preview.scroll.offset == preview.scroll.max);
        }
    }
}

const HELP_TEXT: &str = "\
a        Apply: File -> Live (details: this parameter only)\n\
s        Save: File <- Live (details: this parameter only)\n\
d        Toggle differences\n\
/        Find parameter names; n/N next/previous\n\
Enter    Keep find; Esc restores; Ctrl+U clears; Backspace deletes\n\
r        Refresh\n\
j/k, ↑↓  Select or scroll\n\
Space    Select file / node\n\
Enter    Parameter details / select item\n\
Mouse    Click row, wheel to scroll\n\
1/2/3    Files / Nodes / Parameters\n\
Tab      Cycle panels\n\
e        Edit YAML / jump to parameter from details\n\
:        Run a shell command\n\
v        Toggle detail layout\n\
q/Ctrl-C Quit\n\n\
Apply / Save confirmation:\n\
Enter/y  Confirm\n\
Esc/n    Cancel\n\
Status symbols:\n\
=  Same\n\
*  Different\n\
!  Type mismatch\n\
↑  File only\n\
↓  Live only";

const HELP_EFFECTIVE: &str = "\
Effective YAML: node only\n\
a        Apply all effective values to the selected node only.\n\
a in details: apply this parameter only.\n\
s        Save exact definitions only; skip shared parameters.\n\
S        Save all winning exact and shared definitions; review impact.\n\
s in details: save this parameter; shared definitions require impact review.\n\
Shared Save: Enter/y confirms after full review; Esc/n cancels.\n\
e        Edit YAML / jump to the current winning definition.\n\
:        Run a shell command.\n\
Enter/y confirms; Esc/n cancels.\n\n\
d        Toggle differences\n\
/        Find parameter names; n/N next/previous\n\
Enter    Keep find; Esc restores; Ctrl+U clears; Backspace deletes\n\
r        Refresh\n\
j/k, ↑↓  Select or scroll\n\
Space    Select file / node\n\
Enter    Parameter details / select item\n\
Mouse    Click row, wheel to scroll\n\
1/2/3    Files / Nodes / Parameters\n\
Tab      Cycle panels\n\
v        Toggle detail layout\n\
q/Ctrl-C Quit\n\n\
Status symbols:\n\
=  Same\n\
*  Different\n\
!  Type mismatch\n\
↑  File only\n\
↓  Live only";

fn render_help(frame: &mut Frame, scroll: &mut PanelScroll, effective: bool) {
    let text = if effective { HELP_EFFECTIVE } else { HELP_TEXT };
    render_read_only_panel(
        frame,
        "Keyboard help",
        Text::raw(text),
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

fn detail_field(
    label: &'static str,
    color: Color,
    field: Option<&Field>,
) -> (Line<'static>, Option<Line<'static>>) {
    let style = Style::default().fg(color).add_modifier(Modifier::BOLD);
    match field {
        Some(field) => (
            Line::styled(format!("{label} ({})", field.kind), style),
            Some(if field.kind == "not_set" {
                Line::raw("(not set)")
            } else {
                detail_value(&field.value)
            }),
        ),
        None => (Line::styled(format!("{label} (absent)"), style), None),
    }
}

fn detail_origins(row: &ComparisonRow, effective: bool) -> Vec<Line<'static>> {
    if !effective || row.file.is_none() {
        return Vec::new();
    }
    match &row.origin {
        Some(selector) => {
            let mut lines = vec![detail_value(&format!("Defined by: {selector}"))];
            if !crate::valid_fqn(selector) {
                lines.push(Line::styled(
                    "Shared selector: changing it may affect other current or future nodes.",
                    Style::default().fg(Color::Yellow),
                ));
            }
            lines
        }
        None => vec![Line::styled(
            "Defined by: unknown",
            Style::default().fg(Color::Yellow),
        )],
    }
}

fn detail_text(row: &ComparisonRow, effective: bool) -> Text<'static> {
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
    let (file_heading, file) = detail_field(
        if effective {
            "Effective YAML"
        } else {
            "File YAML"
        },
        FILE_COLOR,
        row.file.as_ref(),
    );
    let (live_heading, live) = detail_field("Live ROS", LIVE_COLOR, row.live.as_ref());
    lines.push(file_heading);
    lines.extend(detail_origins(row, effective));
    lines.extend(file);
    lines.push(Line::default());
    lines.push(live_heading);
    lines.extend(live);
    Text::from(lines)
}

fn detail_prefers_columns(row: &ComparisonRow) -> bool {
    [row.file.as_ref(), row.live.as_ref()]
        .into_iter()
        .flatten()
        .any(|field| {
            field.kind.ends_with("_array")
                || (field.kind == "string" && detail_value(&field.value).width() > 36)
        })
}

fn render_detail(
    frame: &mut Frame,
    row: &ComparisonRow,
    prefer_columns: bool,
    scroll: &mut PanelScroll,
    effective: bool,
    error: Option<&str>,
    must_refresh: bool,
) {
    let area = frame.area();
    let name = detail_value(&row.name.escape_debug().to_string());
    let columns_available =
        area.width >= 80 && area.height >= 10 && name.width() <= usize::from(area.width);
    let shared_edit = effective
        && row.status == Status::Different
        && row
            .origin
            .as_ref()
            .is_some_and(|selector| !crate::valid_fqn(selector));
    let controls = if shared_edit {
        if columns_available && prefer_columns {
            "a: apply this | s: save shared | e: edit | Esc: close | j/k: scroll | v: stack"
        } else if columns_available {
            "a: apply this | s: save shared | e: edit | Esc: close | j/k: scroll | v: side by side"
        } else if area.width >= 75 {
            "a: apply this | s: save shared | e: edit | Esc: close"
        } else {
            "a:apply s:shared e:edit Esc:close"
        }
    } else if row.status == Status::Different {
        match (columns_available, prefer_columns, area.width) {
            (true, true, 100..) => {
                "a: apply this | s: save this | e: edit | Esc: close | j/k: scroll | v: stack"
            }
            (true, false, 100..) => {
                "a: apply this | s: save this | e: edit | Esc: close | j/k: scroll | v: side by side"
            }
            (true, true, _) => "a:apply this s:save this e:edit Esc:close j/k:scroll v:stack",
            (true, false, _) => {
                "a:apply this s:save this e:edit Esc:close j/k:scroll v:side by side"
            }
            (false, _, 60..) => "a: apply this | s: save this | e: edit | Esc: close | j/k: scroll",
            (false, _, 40..) => "a:apply s:save e:edit Esc:close",
            _ => "a/s:sync this Esc:close",
        }
    } else if columns_available && prefer_columns {
        "e: edit YAML | Enter/Esc: close | j/k: scroll | v: stack"
    } else if columns_available {
        "e: edit YAML | Enter/Esc: close | j/k: scroll | v: side by side"
    } else if area.width < 40 {
        "e:edit Esc:close j/k:scroll"
    } else {
        "e: edit YAML | Enter/Esc: close | j/k: scroll"
    };
    if let Some(error) = error {
        let mut text = detail_text(row, effective);
        text.lines.insert(
            0,
            Line::styled(
                error.escape_debug().to_string(),
                Style::default().fg(Color::Red),
            ),
        );
        let controls = if must_refresh {
            "r: refresh | Esc: close | j/k: scroll"
        } else {
            controls
        };
        render_read_only_panel(
            frame,
            if effective {
                "Details (node only)"
            } else {
                "Parameter details"
            },
            text,
            controls,
            scroll,
        );
    } else if columns_available && prefer_columns {
        render_detail_columns(frame, row, name, controls, scroll, effective);
    } else {
        render_read_only_panel(
            frame,
            if effective {
                "Details (node only)"
            } else {
                "Parameter details"
            },
            detail_text(row, effective),
            controls,
            scroll,
        );
    }
}

fn render_detail_columns(
    frame: &mut Frame,
    row: &ComparisonRow,
    name: Line<'static>,
    controls: &'static str,
    scroll: &mut PanelScroll,
    effective: bool,
) {
    let [heading, name_area, status_area, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let (marker, style) = status_marker(row.status);
    frame.render_widget(
        Paragraph::new(if effective {
            "Details (node only)"
        } else {
            "Parameter details"
        })
        .style(
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        heading,
    );
    frame.render_widget(Paragraph::new(name), name_area);
    frame.render_widget(
        Paragraph::new(Line::styled(
            format!("{marker} {}", row.status.label().replace('_', " ")),
            style,
        )),
        status_area,
    );

    let [file_area, live_area] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)]).areas(body);
    let column = |label, color, field, area, mut lines: Vec<Line<'static>>| {
        let (heading, value) = detail_field(label, color, field);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title_top(padded_title(heading));
        let inner = block.inner(area);
        lines.push(value.unwrap_or_default());
        let value = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
        let total = value.line_count(inner.width);
        (block, inner, value, total)
    };
    let (file_block, file_inner, file, file_total) = column(
        if effective {
            "Effective YAML"
        } else {
            "File YAML"
        },
        FILE_COLOR,
        row.file.as_ref(),
        file_area,
        detail_origins(row, effective),
    );
    let (live_block, live_inner, live, live_total) = column(
        "Live ROS",
        LIVE_COLOR,
        row.live.as_ref(),
        live_area,
        Vec::new(),
    );
    // Both values move through the same wrapped-line offset. Keep the
    // headings visible and permit reaching the longer value's end.
    let total = file_total.max(live_total);
    scroll.fit(total, file_inner.height);
    frame.render_widget(file_block, file_area);
    frame.render_widget(live_block, live_area);
    frame.render_widget(file.scroll((scroll.offset, 0)), file_inner);
    frame.render_widget(live.scroll((scroll.offset, 0)), live_inner);
    render_read_only_footer(frame, footer, controls, scroll, total, file_inner.height);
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
    render_read_only_footer(frame, footer, controls, scroll, total, body.height);
}

fn render_read_only_footer(
    frame: &mut Frame,
    footer: Rect,
    controls: &'static str,
    scroll: &PanelScroll,
    total: usize,
    height: u16,
) {
    let position = format!(
        "{}/{total}",
        (usize::from(scroll.offset) + usize::from(height)).min(total)
    );
    let [controls_area, indicator] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(position.len() as u16 + 1),
    ])
    .areas(footer);
    frame.render_widget(Paragraph::new(controls), controls_area);
    frame.render_widget(Paragraph::new(position).right_aligned(), indicator);
}

fn confirmation_area(screen: Rect, description: &str) -> Rect {
    // A compact terminal needs every cell; the previous full-screen review
    // remains available at small viewport sizes.
    if screen.width < 80 || screen.height < 14 {
        return screen;
    }
    let width = (screen.width.saturating_mul(4) / 5)
        .max(88)
        .min(screen.width - 4)
        .min(120);
    let lines = Paragraph::new(preview_text(description))
        .wrap(Wrap { trim: false })
        .line_count(width - 2);
    let height = u16::try_from(lines.saturating_add(3))
        .unwrap_or(u16::MAX)
        .max(8)
        .min(screen.height - 2);
    Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    )
}

fn render_plan(
    frame: &mut Frame,
    area: Rect,
    direction: Direction,
    count: usize,
    effective: bool,
    description: &str,
    scroll: &mut PanelScroll,
) {
    let bordered = area.width >= 48 && area.height >= 8;
    let heading = if count == 0 {
        Line::raw("No changes; shared parameters skipped")
    } else if effective {
        let (file, live) = if area.width < 64 {
            ("Eff.", "Live")
        } else {
            ("Effective YAML", "Live ROS")
        };
        let (action, arrow) = match direction {
            Direction::Apply => ("CONFIRM Apply: ", " -> "),
            Direction::Save => ("CONFIRM Save: ", " <- "),
            Direction::SaveShared => ("CONFIRM Shared Save: ", " <- "),
        };
        Line::from(vec![
            Span::styled(action, direction_style(direction)),
            Span::styled(file, Style::default().fg(FILE_COLOR)),
            Span::raw(arrow),
            Span::styled(live, Style::default().fg(LIVE_COLOR)),
            Span::raw(format!(" ({count})")),
        ])
    } else {
        direction_heading(direction, area.width < 64, count)
    };
    let [body, footer] = if bordered {
        let inner = Block::bordered()
            .border_type(BorderType::Rounded)
            .inner(area);
        Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner)
    } else {
        let [title, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(heading.clone()), title);
        [body, footer]
    };

    // Measure with the same wrapping algorithm used for rendering. The
    // Ratatui version is pinned; avoid duplicating Unicode wrapping logic.
    let message = Paragraph::new(preview_text(description)).wrap(Wrap { trim: false });
    let total = message.line_count(body.width);
    scroll.fit(total, body.height);
    let first = usize::from(scroll.offset) + 1;
    let last = (usize::from(scroll.offset) + usize::from(body.height)).min(total);
    if bordered {
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title_top(padded_title(heading));
        if total > usize::from(body.height) {
            block = block.title_bottom(bottom_position(format!("{first}-{last} of {total}")));
        }
        frame.render_widget(block.border_style(direction_style(direction)), area);
    }
    frame.render_widget(message.scroll((scroll.offset, 0)), body);

    if count == 0 {
        frame.render_widget(Paragraph::new("Esc/n: close | j/k: scroll"), footer);
    } else if direction == Direction::SaveShared && scroll.offset < scroll.max {
        frame.render_widget(Paragraph::new("Scroll to end | Esc/n: cancel"), footer);
    } else if !bordered && total > usize::from(body.height) {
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

type Prepared = std::result::Result<(Plan, Vec<ComparisonRow>), (String, bool)>;

enum Output {
    Refreshed(std::result::Result<(Vec<ComparisonRow>, bool), String>),
    Prepared(Prepared),
    Executed(std::result::Result<String, String>),
}

impl Output {
    fn failure(job: Job, error: String) -> Self {
        match job {
            Job::Refresh | Job::RefreshAfterWrite => Self::Refreshed(Err(error)),
            Job::Prepare(_) => Self::Prepared(Err((error, false))),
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
        Output::Refreshed(result) => {
            let rows = result.map(|(rows, effective)| {
                app.effective = effective;
                rows
            });
            app.finish_refresh(rows);
        }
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
    scope: Scope,
) {
    if pending.is_some() {
        return;
    }
    if job == Job::Execute
        && plan
            .as_ref()
            .is_some_and(|p| p.effective() != app.effective)
    {
        app.error = Some("YAML mode changed; refresh first; no write".into());
        app.must_refresh = true;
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
    let expected_effective = app.effective;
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
                    Plan::prepare(&path, &target, direction, scope, expected_effective)
                        .map_err(|e| (e.to_string(), e.downcast_ref::<ModeChanged>().is_some())),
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
    Edit(Option<String>),
    Shell(String),
}

// The external command is supplied by the terminal user. Like editor
// handoff, run it only after the alternate screen and raw mode are restored.
fn run_shell(command: &str) -> String {
    let shell = env::var_os("SHELL")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let notice = match Command::new(shell).arg("-c").arg(command).status() {
        Ok(status) if status.success() => "Shell command completed".to_owned(),
        Ok(status) => format!("Shell command: {status}"),
        Err(error) => format!("Shell command failed to start: {error}"),
    };
    println!("\n{notice}");
    print!("Press Enter to return to anbai...");
    let _ = io::stdout().flush();
    let _ = io::stdin().read_line(&mut String::new());
    notice
}

fn editor_arguments(
    command: &OsStr,
    file: &Path,
    position: Option<preview::SourcePosition>,
) -> (Vec<OsString>, bool) {
    let fallback = || (vec![file.as_os_str().to_owned()], false);
    let Some(position) = position else {
        return fallback();
    };
    let line = position.line;
    let Some(command) = command.to_str() else {
        return fallback();
    };
    // Only recognize simple commands and flags. Arbitrary user shell commands
    // retain the existing file-only contract rather than guessing their syntax.
    let mut words = command.split_ascii_whitespace();
    let Some(program) = words.next() else {
        return fallback();
    };
    let simple = |word: &str| {
        word.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-=:+".contains(&b))
    };
    if !simple(program) || !words.all(simple) {
        return fallback();
    }
    let argument = |arg: String| (vec![arg.into(), file.as_os_str().to_owned()], true);
    match Path::new(program).file_name().and_then(OsStr::to_str) {
        Some("vim" | "nvim") => argument(format!("+call cursor({line},{})", position.byte_column)),
        Some("nano") => argument(
            position
                .plain_column
                .map_or_else(|| format!("+{line}"), |column| format!("+{line},{column}")),
        ),
        Some("emacs" | "emacsclient") => argument(position.plain_column.map_or_else(
            || format!("+{line}"),
            |column| format!("+{line}:{}", column - 1),
        )),
        // Generic vi has no portable column startup argument.
        Some("vi") => argument(format!("+{line}")),
        Some("code" | "code-insiders" | "codium") => {
            let mut location = file.as_os_str().to_owned();
            location.push(format!(":{line}:{}", position.utf16_column));
            (vec!["--goto".into(), location], true)
        }
        _ => fallback(),
    }
}

fn open_editor(file: &Path, parameter: Option<(&str, &str)>) -> String {
    let result = (|| -> io::Result<_> {
        let file = path::absolute(file)?;
        let position =
            parameter.and_then(|(node, name)| preview::source_position(&file, node, name).ok());
        let mut command = env::var_os("VISUAL")
            .filter(|value| !value.is_empty())
            .or_else(|| env::var_os("EDITOR").filter(|value| !value.is_empty()))
            .unwrap_or_else(|| "vi".into());
        let (args, positioned) = editor_arguments(&command, &file, position);
        let notice = if parameter.is_none() || positioned {
            None
        } else if position.is_none() {
            Some("parameter location unavailable; opened file")
        } else {
            Some("editor line jump unsupported; opened file")
        };
        // The user-configured editor command may include flags. Pass the path
        // and optional location as separate shell arguments, not shell code.
        command.push(" \"$@\"");
        let status = Command::new("sh")
            .arg("-c")
            .arg(command)
            .arg("anbai-editor")
            .args(args)
            .status()?;
        Ok((status, notice))
    })();
    match result {
        Ok((status, notice)) => {
            let message = if status.success() {
                "Editor closed".to_owned()
            } else {
                format!("Editor exited ({status})")
            };
            match notice {
                Some(notice) => format!("{message}; {notice}"),
                None => message,
            }
        }
        Err(error) => format!("Editor could not start: {error}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Files,
    Nodes,
    Parameters,
}

struct Workspace {
    files: Vec<PathBuf>,
    nodes: Vec<String>,
    file_index: usize,
    effective: bool,
    target: String,
    file_cursor: ListState,
    node_cursor: ListState,
    focus: Focus,
    navigation_error: Option<String>,
    file_rows: Rect,
    node_rows: Rect,
}

impl Workspace {
    fn new(files: &[&str], target: Option<&str>) -> Result<Self> {
        let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        let first = files.first().ok_or("no YAML file")?;
        let (mut nodes, effective) = match preview::node_selection(first) {
            Ok(selection) => selection,
            Err(_) if target.is_some() => (vec![], false),
            Err(error) => return Err(error),
        };
        let name = match target {
            Some(name) => {
                if !nodes.iter().any(|node| node == name) {
                    nodes.push(name.to_owned());
                    nodes.sort();
                }
                name.to_owned()
            }
            None => nodes.first().ok_or(if effective {
                "wildcard-only file requires a concrete node: anbai tui FILE /fully/qualified/node"
            } else {
                "no selectable node"
            })?.clone(),
        };
        let mut workspace = Self {
            files,
            nodes,
            file_index: 0,
            effective,
            target: name,
            file_cursor: ListState::default(),
            node_cursor: ListState::default(),
            focus: if target.is_some() {
                Focus::Parameters
            } else {
                Focus::Nodes
            },
            navigation_error: None,
            file_rows: Rect::default(),
            node_rows: Rect::default(),
        };
        workspace.reset_cursors();
        if !workspace.has_navigation() {
            workspace.focus = Focus::Parameters;
        }
        Ok(workspace)
    }

    fn has_navigation(&self) -> bool {
        self.files.len() > 1 || self.nodes.len() > 1
    }

    fn path(&self) -> &Path {
        &self.files[self.file_index]
    }

    fn reset_cursors(&mut self) {
        self.file_cursor.select(Some(self.file_index));
        self.node_cursor
            .select(self.nodes.iter().position(|node| node == &self.target));
    }

    fn refresh_nodes(&mut self) {
        // Do not discard the current target merely because an editor removed it.
        // Its next comparison will fail closed until another target is selected.
        if let Ok((mut nodes, effective)) = preview::node_selection(self.path()) {
            self.effective = effective;
            if !nodes.contains(&self.target) {
                nodes.push(self.target.clone());
                nodes.sort();
            }
            self.nodes = nodes;
            self.reset_cursors();
        }
    }

    fn cycle(&mut self, backwards: bool) {
        let panels: &[Focus] = if self.files.len() > 1 {
            &[Focus::Files, Focus::Nodes, Focus::Parameters]
        } else if self.nodes.len() > 1 {
            &[Focus::Nodes, Focus::Parameters]
        } else {
            &[Focus::Parameters]
        };
        let index = panels
            .iter()
            .position(|focus| *focus == self.focus)
            .unwrap_or(0);
        self.focus = panels[if backwards {
            (index + panels.len() - 1) % panels.len()
        } else {
            (index + 1) % panels.len()
        }];
    }

    fn focus(&mut self, focus: Focus) {
        self.focus = focus;
        self.reset_cursors();
        self.navigation_error = None;
    }

    // A cursor move is read-only. Only Space or Enter changes the active pair.
    // Return true when a new snapshot must be obtained.
    fn select_file(&mut self) -> bool {
        let index = self.file_cursor.selected().unwrap_or(self.file_index);
        match preview::node_selection(&self.files[index]) {
            Ok((mut nodes, effective)) if effective || !nodes.is_empty() => {
                let changed_file = index != self.file_index;
                let target = if effective || (!changed_file && nodes.contains(&self.target)) {
                    self.target.clone()
                } else {
                    nodes[0].clone()
                };
                if effective && !nodes.contains(&target) {
                    nodes.push(target.clone());
                    nodes.sort();
                }
                let changed = changed_file || self.target != target || self.effective != effective;
                self.file_index = index;
                self.effective = effective;
                self.nodes = nodes;
                self.target = target;
                self.focus(if self.nodes.len() > 1 {
                    Focus::Nodes
                } else {
                    Focus::Parameters
                });
                changed
            }
            Ok(_) => {
                self.navigation_error = Some("No selectable node".into());
                false
            }
            Err(error) => {
                self.navigation_error = Some(format!("Cannot read file: {error}"));
                false
            }
        }
    }

    fn select_node(&mut self) -> bool {
        let Some(name) = self.node_cursor.selected().and_then(|i| self.nodes.get(i)) else {
            return false;
        };
        let changed = self.target != *name;
        self.target = name.clone();
        self.focus(Focus::Parameters);
        changed
    }

    fn move_cursor(&mut self, down: bool) {
        let (state, count) = match self.focus {
            Focus::Files => (&mut self.file_cursor, self.files.len()),
            Focus::Nodes => (&mut self.node_cursor, self.nodes.len()),
            Focus::Parameters => return,
        };
        let index = state.selected().unwrap_or(0);
        state.select((count > 0).then_some(if down {
            (index + 1).min(count.saturating_sub(1))
        } else {
            index.saturating_sub(1)
        }));
    }

    fn file_labels(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|file| {
                let name = file.file_name().unwrap_or(file.as_os_str());
                let duplicate = self
                    .files
                    .iter()
                    .filter(|candidate| candidate.file_name() == Some(name))
                    .count()
                    > 1;
                if duplicate {
                    file.to_string_lossy()
                } else {
                    name.to_string_lossy()
                }
                .escape_debug()
                .to_string()
            })
            .collect()
    }

    fn navigation_panel(&mut self, frame: &mut Frame, area: Rect, which: Focus) {
        let labels = if which == Focus::Files {
            self.file_labels()
        } else {
            self.nodes.clone()
        };
        let (title, state, active) = match which {
            Focus::Files => ("[1]─Files", &mut self.file_cursor, Some(self.file_index)),
            Focus::Nodes => (
                "[2]─Nodes",
                &mut self.node_cursor,
                self.nodes.iter().position(|node| node == &self.target),
            ),
            Focus::Parameters => unreachable!(),
        };
        let items = labels.into_iter().enumerate().map(|(index, label)| {
            let marker = if Some(index) == active { "* " } else { "  " };
            ListItem::new(format!("{marker}{label}"))
        });
        let focused = self.focus == which;
        let style = if focused {
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .title_top(padded_title(Line::styled(title, style)))
            .border_style(style);
        match which {
            Focus::Files => self.file_rows = block.inner(area),
            Focus::Nodes => self.node_rows = block.inner(area),
            Focus::Parameters => unreachable!(),
        }
        let list = List::new(items)
            .block(block)
            .highlight_style(if focused {
                Style::default()
                    .bg(Color::DarkGray)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            })
            .highlight_symbol(if focused { "> " } else { "  " });
        frame.render_stateful_widget(list, area, state);
    }

    fn render(&mut self, frame: &mut Frame, app: &mut App) {
        let area = frame.area();
        self.file_rows = Rect::default();
        self.node_rows = Rect::default();
        app.parameter_rows = Rect::default();
        if area.width < MIN_WIDTH
            || area.height < MIN_HEIGHT
            || app.panel.is_some()
            || app.pending_detail.is_some()
            || matches!(app.busy, Some(Job::Execute | Job::RefreshAfterWrite))
        {
            app.render(frame, &self.target, self.path());
            return;
        }
        app.can_confirm = false;
        app.show_target = self.has_navigation();
        app.parameter_focus = self.focus == Focus::Parameters;
        if !self.has_navigation() {
            app.render(frame, &self.target, self.path());
            return;
        }
        let wide = area.width >= 100 && area.height >= 10;
        if wide {
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            let [navigation, comparison] =
                Layout::horizontal([Constraint::Percentage(27), Constraint::Fill(1)]).areas(body);
            if self.files.len() > 1 {
                let [files, nodes] =
                    Layout::vertical([Constraint::Percentage(40), Constraint::Fill(1)])
                        .areas(navigation);
                self.navigation_panel(frame, files, Focus::Files);
                self.navigation_panel(frame, nodes, Focus::Nodes);
            } else {
                self.navigation_panel(frame, navigation, Focus::Nodes);
            }
            app.render_comparison(frame, &self.target, self.path(), comparison, Some(footer));
            if self.focus != Focus::Parameters && app.busy.is_none() {
                self.render_navigation_footer(frame, footer);
            }
        } else if self.focus == Focus::Parameters {
            app.render_comparison(frame, &self.target, self.path(), area, None);
        } else {
            let [body, footer] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            self.navigation_panel(frame, body, self.focus);
            if app.busy.is_some() {
                frame.render_widget(Paragraph::new(app.state_label()), footer);
            } else {
                self.render_navigation_footer(frame, footer);
            }
        }
        app.render_preview(frame);
        app.render_shell_prompt(frame);
    }

    fn render_navigation_footer(&self, frame: &mut Frame, footer: Rect) {
        let text = self
            .navigation_error
            .as_deref()
            .unwrap_or(if footer.width >= 70 {
                "Space: select | 1/2/3: panel | Tab | q: quit | ?: help | : shell"
            } else {
                "Space: select  1/2/3  Tab  q  ?"
            });
        frame.render_widget(Clear, footer);
        frame.render_widget(
            Paragraph::new(text.escape_debug().to_string()).style(Style::default().fg(
                if self.navigation_error.is_some() {
                    Color::Red
                } else {
                    Color::Green
                },
            )),
            footer,
        );
    }

    // A mouse event only changes focus/cursor or scrolls a modal. A file or
    // node becomes active with Space/Enter, and writes still need keyboard confirmation.
    fn handle_mouse(&mut self, app: &mut App, mouse: MouseEvent) {
        if app.busy.is_some()
            || app.search.is_some()
            || app.shell.is_some()
            || mouse.modifiers != KeyModifiers::NONE
        {
            return;
        }
        let scroll_down = match mouse.kind {
            MouseEventKind::ScrollDown => Some(true),
            MouseEventKind::ScrollUp => Some(false),
            MouseEventKind::Down(MouseButton::Left) => None,
            _ => return,
        };
        if let Some(preview) = &mut app.preview {
            if let Some(down) = scroll_down {
                if down {
                    preview.scroll.down();
                } else {
                    preview.scroll.up();
                }
            }
            return;
        }
        if let Some(panel) = &mut app.panel {
            if let Some(down) = scroll_down {
                if down {
                    panel.scroll_mut().down();
                } else {
                    panel.scroll_mut().up();
                }
            }
            return;
        }
        let contains = |area: Rect| {
            mouse.column >= area.x
                && mouse.column < area.right()
                && mouse.row >= area.y
                && mouse.row < area.bottom()
        };
        let focus = if contains(self.file_rows) {
            Focus::Files
        } else if contains(self.node_rows) {
            Focus::Nodes
        } else if contains(app.parameter_rows) {
            Focus::Parameters
        } else {
            return;
        };
        // Preserve list offsets from the last rendered frame for hit testing.
        self.focus = focus;
        self.navigation_error = None;
        if let Some(down) = scroll_down {
            if focus == Focus::Parameters {
                app.handle(KeyEvent::new(
                    if down { KeyCode::Down } else { KeyCode::Up },
                    KeyModifiers::NONE,
                ));
            } else {
                self.move_cursor(down);
            }
            return;
        }
        match focus {
            Focus::Files => {
                let index = self.file_cursor.offset() + usize::from(mouse.row - self.file_rows.y);
                if index < self.files.len() {
                    self.file_cursor.select(Some(index));
                }
            }
            Focus::Nodes => {
                let index = self.node_cursor.offset() + usize::from(mouse.row - self.node_rows.y);
                if index < self.nodes.len() {
                    self.node_cursor.select(Some(index));
                }
            }
            Focus::Parameters => {
                let index = app.selection.offset() + usize::from(mouse.row - app.parameter_rows.y);
                if index < app.entries().len() {
                    app.selection.select(Some(index));
                }
            }
        }
    }
}

struct InputCapture;

impl InputCapture {
    fn enable() -> io::Result<Self> {
        let capture = Self;
        crossterm::execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste)?;
        Ok(capture)
    }
}

impl Drop for InputCapture {
    fn drop(&mut self) {
        let _ = crossterm::execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    }
}

pub(super) fn run(files: &[&str], target: Option<&str>) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("TUI requires a terminal".into());
    }
    let mut workspace = Workspace::new(files, target)?;
    let mut app = App::new();
    app.effective = workspace.effective;
    let mut pending = None;
    let mut external_notice = None;
    let result: io::Result<()> = loop {
        let session: io::Result<SessionExit> = ratatui::run(|terminal| {
            // Disable capture before leaving the TUI (including editor handoff).
            let _input = InputCapture::enable()?;
            if external_notice.is_some() {
                while event::poll(Duration::ZERO)? {
                    event::read()?;
                }
                workspace.refresh_nodes();
                app.effective |= workspace.effective;
            }
            start_work(
                &mut app,
                &mut pending,
                Job::Refresh,
                workspace.path(),
                &workspace.target,
                None,
                Scope::All,
            );
            app.notice = external_notice.take();
            loop {
                let completed = poll_work(&mut app, &mut pending);
                if matches!(completed, Some(Job::Prepare(_))) && app.preview.is_some() {
                    while event::poll(Duration::ZERO)? {
                        if let Event::Key(key) = event::read()?
                            && quit_key(key)
                        {
                            return Ok(SessionExit::Quit);
                        }
                    }
                }
                if completed == Some(Job::Execute) && app.error.is_none() {
                    start_work(
                        &mut app,
                        &mut pending,
                        Job::RefreshAfterWrite,
                        workspace.path(),
                        &workspace.target,
                        None,
                        Scope::All,
                    );
                }
                terminal.draw(|frame| workspace.render(frame, &mut app))?;
                if event::poll(Duration::from_millis(100))? {
                    let event = event::read()?;
                    if let Event::Mouse(mouse) = event {
                        let size = terminal.size()?;
                        if size.width >= MIN_WIDTH && size.height >= MIN_HEIGHT {
                            workspace.handle_mouse(&mut app, mouse);
                        }
                        continue;
                    }
                    if let Event::Paste(text) = &event {
                        if let Some(input) = &mut app.shell {
                            input.insert(text);
                        }
                        continue;
                    }
                    if let Event::Key(key) = event {
                        let size = terminal.size()?;
                        let usable = size.width >= MIN_WIDTH && size.height >= MIN_HEIGHT;
                        if !usable {
                            app.can_confirm = false;
                            if app.shell.is_some() && key.code == KeyCode::Enter {
                                continue;
                            }
                        }
                        // Navigation never runs during a modal or a worker. In particular,
                        // a confirmed plan cannot outlive a change of active file/node.
                        if app.busy.is_none()
                            && app.preview.is_none()
                            && app.panel.is_none()
                            && app.search.is_none()
                            && app.shell.is_none()
                            && !quit_key(key)
                        {
                            let press = key.kind == KeyEventKind::Press;
                            let normal = key.modifiers == KeyModifiers::NONE;
                            if usable && press {
                                let focus = match key.code {
                                    KeyCode::Char('1') if normal && workspace.files.len() > 1 => {
                                        Some(Focus::Files)
                                    }
                                    KeyCode::Char('2') if normal && workspace.has_navigation() => {
                                        Some(Focus::Nodes)
                                    }
                                    KeyCode::Char('3') | KeyCode::Esc if normal => {
                                        Some(Focus::Parameters)
                                    }
                                    _ => None,
                                };
                                if let Some(focus) = focus {
                                    workspace.focus(focus);
                                    continue;
                                }
                                if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
                                    workspace.cycle(
                                        key.code == KeyCode::BackTab
                                            || key.modifiers.contains(KeyModifiers::SHIFT),
                                    );
                                    workspace.reset_cursors();
                                    continue;
                                }
                            }
                            if workspace.focus != Focus::Parameters
                                && !matches!(key.code, KeyCode::Char('?' | ':'))
                            {
                                if usable
                                    && normal
                                    && matches!(
                                        key.kind,
                                        KeyEventKind::Press | KeyEventKind::Repeat
                                    )
                                {
                                    match key.code {
                                        KeyCode::Down | KeyCode::Char('j') => {
                                            workspace.move_cursor(true)
                                        }
                                        KeyCode::Up | KeyCode::Char('k') => {
                                            workspace.move_cursor(false)
                                        }
                                        KeyCode::Char(' ') | KeyCode::Enter if press => {
                                            let changed = match workspace.focus {
                                                Focus::Files => workspace.select_file(),
                                                Focus::Nodes => workspace.select_node(),
                                                Focus::Parameters => unreachable!(),
                                            };
                                            if changed {
                                                app = App::new();
                                                app.effective = workspace.effective;
                                                start_work(
                                                    &mut app,
                                                    &mut pending,
                                                    Job::Refresh,
                                                    workspace.path(),
                                                    &workspace.target,
                                                    None,
                                                    Scope::All,
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                continue;
                            }
                        }
                        match app.handle(key) {
                            Action::Quit => return Ok(SessionExit::Quit),
                            Action::Edit => return Ok(SessionExit::Edit(None)),
                            Action::EditParameter(name) => {
                                return Ok(SessionExit::Edit(Some(name)));
                            }
                            Action::Shell(command) => return Ok(SessionExit::Shell(command)),
                            Action::Refresh => {
                                workspace.refresh_nodes();
                                app.effective |= workspace.effective;
                                start_work(
                                    &mut app,
                                    &mut pending,
                                    Job::Refresh,
                                    workspace.path(),
                                    &workspace.target,
                                    None,
                                    Scope::All,
                                )
                            }
                            Action::Prepare(direction, scope) => start_work(
                                &mut app,
                                &mut pending,
                                Job::Prepare(direction),
                                workspace.path(),
                                &workspace.target,
                                None,
                                scope,
                            ),
                            Action::Execute => {
                                if let Some(preview) = app.preview.take() {
                                    app.can_confirm = false;
                                    // A write refresh may change every row.
                                    app.panel = None;
                                    start_work(
                                        &mut app,
                                        &mut pending,
                                        Job::Execute,
                                        workspace.path(),
                                        &workspace.target,
                                        Some(preview.plan),
                                        Scope::All,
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
            Ok(SessionExit::Edit(parameter)) => {
                external_notice = Some(open_editor(
                    workspace.path(),
                    parameter
                        .as_deref()
                        .map(|name| (workspace.target.as_str(), name)),
                ));
            }
            Ok(SessionExit::Shell(command)) => {
                external_notice = Some(run_shell(&command));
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
            origin: None,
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
    fn effective_origins_are_visible_in_both_detail_layouts() {
        let mut app = App::new();
        let mut row = entry("gain", Status::Different);
        row.origin = Some("/robot/**".into());
        finish(&mut app, Output::Refreshed(Ok((vec![row], true))));
        let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert!(app.handle(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) == Action::None);
        for _ in 0..2 {
            let details = display(&mut app, 110, 24);
            assert!(details.contains("Defined by: /robot/**"), "{details}");
            assert!(details.contains("Shared selector"), "{details}");
            assert!(details.contains("future nodes"), "{details}");
            assert!(
                details.contains("1.0") && details.contains("2.0"),
                "{details}"
            );
            app.handle(press('v'));
        }

        app.rows[0].origin = Some("/robot/controller".into());
        let details = display(&mut app, 110, 24);
        assert!(
            details.contains("Defined by: /robot/controller"),
            "{details}"
        );
        assert!(!details.contains("Shared selector"), "{details}");
        app.rows[0].origin = None;
        assert!(display(&mut app, 110, 24).contains("Defined by: unknown"));
        app.rows[0].file = None;
        assert!(!display(&mut app, 110, 24).contains("Defined by:"));
    }

    #[test]
    fn shared_save_requires_different_known_shared_detail() {
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (origin, status, expected) in [
            (Some("/robot/*"), Status::Different, true),
            (Some("/robot/controller"), Status::Different, false),
            (None, Status::Different, false),
            (Some("/robot/*"), Status::Same, false),
            (Some("/robot/*"), Status::TypeMismatch, false),
        ] {
            let mut app = App::new();
            let mut row = entry("gain", status);
            row.origin = origin.map(str::to_owned);
            finish(&mut app, Output::Refreshed(Ok((vec![row], true))));
            assert!(
                app.handle(press(KeyCode::Char('S')))
                    == Action::Prepare(Direction::SaveShared, Scope::SharedAll)
            );
            assert!(app.handle(press(KeyCode::Enter)) == Action::None);
            let text = display(&mut app, 110, 24);
            assert_eq!(text.contains("s: save shared"), expected, "{text}");
            assert!(
                app.handle(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT)) == Action::None
            );
            let action = app.handle(press(KeyCode::Char('s')));
            if expected {
                assert!(
                    action
                        == Action::Prepare(
                            Direction::SaveShared,
                            Scope::SharedParameter {
                                name: "gain".into(),
                                selector: "/robot/*".into(),
                            },
                        )
                );
            } else if status == Status::Different {
                assert!(
                    action == Action::Prepare(Direction::Save, Scope::Parameter("gain".into()))
                );
            } else {
                assert!(action == Action::None);
            }
        }
    }

    #[test]
    fn effective_snapshot_allows_sync_and_editor() {
        let mut app = App::new();
        finish(
            &mut app,
            Output::Refreshed(Ok((vec![entry("gain", Status::Different)], true))),
        );
        let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        for (width, height) in [(110, 24), (32, 8)] {
            let screen = display(&mut app, width, height);
            assert!(screen.contains("Node only"), "{screen}");
            assert!(
                screen.contains("a: apply") && screen.contains("s: save"),
                "{screen}"
            );
            if width >= 80 {
                assert!(screen.contains("e: edit"), "{screen}");
            }
        }
        assert!(app.handle(press('e')) == Action::Edit);
        assert!(app.handle(press('a')) == Action::Prepare(Direction::Apply, Scope::All));
        assert!(
            app.handle(press('s')) == Action::Prepare(Direction::Save, Scope::ExactDefinitions)
        );
        assert!(
            app.handle(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT))
                == Action::Prepare(Direction::SaveShared, Scope::SharedAll)
        );
        assert!(
            app.handle(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::CONTROL)) == Action::None
        );
        assert!(display(&mut app, 110, 24).contains("S: save all"));
        assert!(app.handle(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) == Action::None);
        assert!(app.handle(press('e')) == Action::EditParameter("gain".into()));
        assert!(app.handle(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)) == Action::None);
        let details = display(&mut app, 110, 24);
        assert!(
            details.contains("Details (node only)") && details.contains("Effective YAML"),
            "{details}"
        );
        assert!(
            details.contains("apply this")
                && details.contains("save this")
                && details.contains("e: edit"),
            "{details}"
        );
        assert!(
            app.handle(press('a'))
                == Action::Prepare(Direction::Apply, Scope::Parameter("gain".into()))
        );
        app.handle(press('?'));
        let help = display(&mut app, 110, 24);
        assert!(help.contains("Effective YAML: node only"), "{help}");
        assert!(!help.contains("Apply: File"), "{help}");
        app.handle(press('?'));
        assert!(
            app.handle(press('s')) == Action::Prepare(Direction::Save, Scope::ExactDefinitions)
        );
        finish(
            &mut app,
            Output::Refreshed(Ok((vec![entry("gain", Status::Different)], false))),
        );
        assert!(app.handle(press('a')) == Action::Prepare(Direction::Apply, Scope::All));
    }

    #[test]
    fn workspace_panels_keep_active_pair_and_fit_compact_view() {
        let mut workspace = Workspace {
            files: vec![PathBuf::from("robot.yaml"), PathBuf::from("drive.yaml")],
            nodes: vec!["/robot/controller".into(), "/robot/drive".into()],
            file_index: 0,
            effective: false,
            target: "/robot/controller".into(),
            file_cursor: ListState::default(),
            node_cursor: ListState::default(),
            focus: Focus::Parameters,
            navigation_error: None,
            file_rows: Rect::default(),
            node_rows: Rect::default(),
        };
        workspace.reset_cursors();
        workspace.focus(Focus::Nodes);
        workspace.move_cursor(true);
        assert_eq!(workspace.target, "/robot/controller");
        workspace.focus(Focus::Parameters);
        assert_eq!(workspace.node_cursor.selected(), Some(0));
        workspace.cycle(false);
        assert_eq!(workspace.focus, Focus::Files);
        workspace.move_cursor(true);
        assert_eq!(workspace.path(), Path::new("robot.yaml"));
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("gain", Status::Different)]));
        let draw = |width, height, workspace: &mut Workspace, app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| workspace.render(frame, app)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..height)
                .map(|y| {
                    (0..width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let full = draw(120, 24, &mut workspace, &mut app);
        assert!(
            full.contains("[1]─Files")
                && full.contains("[2]─Nodes")
                && full.contains("[3]─All parameters"),
            "{full}"
        );
        assert!(
            full.lines().last().unwrap().starts_with("Space: select"),
            "{full}"
        );
        assert!(full.starts_with("╭─[1]─Files"), "{full}");
        // The second file can be highlighted by clicking it, without changing
        // the active target or initiating a write.
        workspace.handle_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: workspace.file_rows.x,
                row: workspace.file_rows.y + 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(workspace.file_cursor.selected(), Some(1));
        assert_eq!(workspace.path(), Path::new("robot.yaml"));
        assert_eq!(workspace.focus, Focus::Files);
        assert!(!app.can_confirm);
        let compact = draw(40, 6, &mut workspace, &mut app);
        assert!(
            compact.contains("[1]─Files")
                && compact.contains("drive.yaml")
                && !compact.contains("gain"),
            "{compact}"
        );
        workspace.focus(Focus::Parameters);
        let compact = draw(40, 6, &mut workspace, &mut app);
        assert!(
            compact.contains("/robot/controller")
                && compact.contains("gain")
                && !compact.contains("[1]─Files"),
            "{compact}"
        );
        workspace.focus(Focus::Nodes);
        workspace.move_cursor(true);
        assert!(workspace.select_node());
        assert_eq!(workspace.target, "/robot/drive");
        assert_eq!(workspace.focus, Focus::Parameters);
        assert_eq!(workspace.path(), Path::new("robot.yaml"));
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
    fn find_keeps_all_rows_and_moves_between_matches() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.finish_refresh(Ok(vec![
            entry("same.gain", Status::Same),
            entry("motor.Gain", Status::Different),
            entry("robot.speed", Status::Different),
            entry("日本語", Status::Different),
        ]));
        app.handle(key(KeyCode::Down));
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        app.handle(key(KeyCode::Char('/')));
        for ch in "gain".chars() {
            assert!(app.handle(key(KeyCode::Char(ch))) == Action::None);
        }
        assert_eq!(app.entries().len(), 4);
        assert_eq!(app.matching_indices(), vec![0, 1]);
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        let screen = display(&mut app, 80, 24);
        assert!(
            screen
                .lines()
                .nth(1)
                .unwrap()
                .contains("Find: /gain | 2 matches")
        );
        assert!(screen.contains("robot.speed"));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| app.render(frame, "/robot/controller", Path::new("robot.yaml")))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let row = app.parameter_rows.y;
        assert_eq!(buffer[(app.parameter_rows.x + 4, row)].fg, Color::Yellow);
        assert_eq!(buffer[(app.parameter_rows.x + 4, row + 2)].fg, Color::Reset);
        assert_eq!(buffer[(app.parameter_rows.x, 1)].fg, FIND_COLOR);
        assert!(
            buffer[(app.parameter_rows.x, 1)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(buffer[(0, 23)].fg, FIND_COLOR);
        let cursor = terminal.get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (app.parameter_rows.x + 11, 1));

        for (width, hint) in [
            (
                80,
                "Enter: keep | Esc: cancel | Ctrl+U: clear | Backspace: delete",
            ),
            (40, "Enter: keep Esc: cancel Ctrl+U: clear"),
            (32, "Enter:OK Esc:cancel Ctrl+U:clear"),
        ] {
            let screen = display(&mut app, width, 24);
            assert!(screen.lines().last().unwrap().contains(hint), "{screen}");
        }
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        terminal
            .draw(|frame| app.render(frame, "/robot/controller", Path::new("robot.yaml")))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert!(
            !buffer[(app.parameter_rows.x, 1)]
                .modifier
                .contains(Modifier::BOLD)
        );
        assert_ne!(buffer[(0, 23)].fg, FIND_COLOR);
        app.handle(key(KeyCode::Char('n')));
        assert_eq!(app.selected_name().as_deref(), Some("same.gain"));
        app.handle(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT));
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        app.handle(key(KeyCode::Down));
        assert_eq!(app.selected_name().as_deref(), Some("robot.speed"));
        app.handle(key(KeyCode::Char('n')));
        assert_eq!(app.selected_name().as_deref(), Some("same.gain"));
        app.handle(key(KeyCode::Char('n')));
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        app.toggle_filter();
        assert_eq!(app.entries().len(), 3);
        assert_eq!(app.matching_indices(), vec![0]);
        app.handle(key(KeyCode::Char('n')));
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        app.handle(key(KeyCode::Enter));
        assert!(matches!(
            app.panel,
            Some(ReadOnlyPanel::Detail { row: 1, .. })
        ));
        app.handle(key(KeyCode::Esc));
        app.handle(key(KeyCode::Char('/')));
        for ch in "asreq123".chars() {
            assert!(app.handle(key(KeyCode::Char(ch))) == Action::None);
        }
        assert_eq!(app.entries().len(), 3);
        assert!(app.matching_indices().is_empty());
        assert!(display(&mut app, 80, 24).contains("0 matches"));
        app.handle(key(KeyCode::Esc));
        assert_eq!(app.query, "gain");
        assert_eq!(app.selected_name().as_deref(), Some("motor.Gain"));
        app.handle(key(KeyCode::Char('/')));
        app.handle(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for ch in "日本語".chars() {
            app.handle(key(KeyCode::Char(ch)));
        }
        app.handle(key(KeyCode::Backspace));
        app.handle(key(KeyCode::Enter));
        assert_eq!(app.query, "日本");
        assert_eq!(app.selected_name().as_deref(), Some("日本語"));
        let compact = display(&mut app, 32, 5);
        assert!(
            compact.contains("Find: /日 本 ") && compact.contains("1 match"),
            "{compact}"
        );
        app.finish_refresh(Ok(vec![entry("日本語", Status::Different)]));
        assert_eq!(app.selected_name().as_deref(), Some("日本語"));
        assert!(
            app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply, Scope::All)
        );
        assert!(
            app.handle(key(KeyCode::Char('s'))) == Action::Prepare(Direction::Save, Scope::All)
        );
        assert_eq!(query_suffix("abcdef", 4), "…def");
        assert_eq!(query_suffix("日本語", 3), "…語");
        assert_eq!(query_suffix("abc", 0), "");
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
        assert!(
            app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply, Scope::All)
        );
        app.begin_refresh();
        app.handle(key(KeyCode::Char('?')));
        assert!(app.panel.is_none());
    }

    #[test]
    fn mismatched_parameter_details_preserve_filter_and_refuse_prepare() {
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
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        assert!(
            app.handle(key(KeyCode::Char('e')))
                == Action::EditParameter("long.parameter.name".into())
        );
        assert!(app.panel.is_none());
        assert!(app.differences_only);
        assert_eq!(app.selected_name().as_deref(), Some("long.parameter.name"));
    }

    #[test]
    fn detail_write_shortcuts_prepare_only_exact_parameter() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.finish_refresh(Ok(vec![
            entry("first", Status::Same),
            entry("gain", Status::Different),
            entry("gain.extra", Status::Different),
        ]));
        app.toggle_filter();
        for (code, direction) in [('a', Direction::Apply), ('s', Direction::Save)] {
            assert!(app.handle(key(KeyCode::Enter)) == Action::None);
            assert!(display(&mut app, 100, 24).contains("a: apply this | s: save this"));
            assert!(app.handle(key(KeyCode::Char('y'))) == Action::None);
            assert!(!app.can_confirm);
            assert!(
                app.handle(key(KeyCode::Char(code)))
                    == Action::Prepare(direction, Scope::Parameter("gain".into()))
            );
            assert!(app.panel.is_none());
            assert_eq!(app.selected_name().as_deref(), Some("gain"));
        }
        assert!(
            app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply, Scope::All)
        );
        assert!(
            app.handle(key(KeyCode::Char('s'))) == Action::Prepare(Direction::Save, Scope::All)
        );
    }

    #[test]
    fn wide_parameter_details_compare_values_and_scroll_to_longer_end() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut row = entry("long.array", Status::Different);
        row.file = Some(Field {
            kind: "integer_array",
            value: format!("[{}111111]", "12, ".repeat(80)),
        });
        row.live = Some(Field {
            kind: "integer_array",
            value: format!("[{}222222]", "34, ".repeat(180)),
        });
        app.finish_refresh(Ok(vec![row]));
        app.handle(key(KeyCode::Enter));
        let initial = display(&mut app, 100, 12);
        let heading = initial
            .lines()
            .find(|line| line.contains("File YAML"))
            .unwrap();
        assert!(heading.contains("Live ROS (integer_array)"), "{initial}");
        assert!(initial.contains("long.array") && initial.contains("* different"));
        assert!(
            initial
                .lines()
                .any(|line| line.contains("[12,") && line.contains("[34,"))
        );
        assert!(!initial.contains("222222"));
        for _ in 0..100 {
            app.handle(key(KeyCode::Down));
        }
        let end = display(&mut app, 100, 12);
        assert!(end.contains("222222"), "{end}");
        assert!(end.contains("File YAML") && end.contains("Live ROS"));
        assert!(end.contains("long.array"));
        for _ in 0..100 {
            app.handle(key(KeyCode::Up));
        }
        let start = display(&mut app, 100, 12);
        assert_eq!(initial, start);
        // At compact widths and heights, the existing stacked detail layout
        // keeps long values accessible instead of squeezing them into columns.
        let compact = display(&mut app, 40, 10);
        assert!(
            !compact
                .lines()
                .any(|line| line.contains("File YAML") && line.contains("Live ROS"))
        );
        for _ in 0..300 {
            app.handle(key(KeyCode::Down));
        }
        assert!(display(&mut app, 40, 10).contains("222222"));
        let resized = display(&mut app, 100, 12);
        assert!(resized.contains("222222"));
        assert!(resized.contains("Live ROS"));
        app.handle(key(KeyCode::Esc));
        assert!(app.panel.is_none());
        assert_eq!(app.selected_name().as_deref(), Some("long.array"));
    }

    #[test]
    fn scalar_details_default_to_stacked_and_allow_layout_toggle() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        for (kind, first, second) in [
            ("double", "1.0", "1.25"),
            ("integer", "1", "2"),
            ("bool", "true", "false"),
            ("string", "\"a\"", "\"b\""),
        ] {
            let mut row = entry("short.value", Status::Different);
            row.file = Some(Field {
                kind,
                value: first.into(),
            });
            row.live = Some(Field {
                kind,
                value: second.into(),
            });
            app.finish_refresh(Ok(vec![row]));
            app.handle(key(KeyCode::Enter));
            let stacked = display(&mut app, 100, 24);
            assert!(
                stacked.contains("a: apply this | s: save this | e: edit | Esc: close | j/k: scroll | v: side by side")
            );
            let has_columns = |text: &str| {
                text.lines()
                    .any(|line| line.contains("File YAML") && line.contains("Live ROS"))
            };
            assert!(!has_columns(&stacked));
            assert!(app.handle(key(KeyCode::Char('v'))) == Action::None);
            let columns = display(&mut app, 100, 24);
            assert!(has_columns(&columns));
            assert!(columns.contains(
                "a: apply this | s: save this | e: edit | Esc: close | j/k: scroll | v: stack"
            ));
            assert!(!has_columns(&display(&mut app, 40, 10)));
            assert!(has_columns(&display(&mut app, 100, 24)));
            app.handle(key(KeyCode::Char('v')));
            assert_eq!(stacked, display(&mut app, 100, 24));
            app.handle(key(KeyCode::Esc));
            assert!(app.panel.is_none());
        }
    }

    #[test]
    fn long_string_prefers_columns() {
        let mut row = entry("long.string", Status::LiveOnly);
        row.live = Some(Field {
            kind: "string",
            value: "abc".repeat(20),
        });
        assert!(detail_prefers_columns(&row));
    }

    #[test]
    fn editor_arguments_keep_file_and_location_separate() {
        let file = Path::new("/tmp/robot 'test;$.yaml");
        let position = preview::SourcePosition {
            line: 42,
            byte_column: 11,
            utf16_column: 11,
            plain_column: Some(11),
        };
        for (editor, expected) in [
            ("vim", "+call cursor(42,11)"),
            ("nvim --clean", "+call cursor(42,11)"),
            ("/usr/bin/nano -l", "+42,11"),
            ("emacsclient", "+42:10"),
            ("vi", "+42"),
        ] {
            let (args, positioned) = editor_arguments(OsStr::new(editor), file, Some(position));
            assert!(positioned);
            assert_eq!(
                args,
                vec![OsString::from(expected), file.as_os_str().to_owned()]
            );
        }
        let (args, positioned) = editor_arguments(OsStr::new("code --wait"), file, Some(position));
        assert!(positioned);
        assert_eq!(
            args,
            vec![
                OsString::from("--goto"),
                OsString::from("/tmp/robot 'test;$.yaml:42:11")
            ]
        );
        let wide = preview::SourcePosition {
            byte_column: 17,
            utf16_column: 12,
            plain_column: None,
            ..position
        };
        for (editor, expected) in [
            ("vim", "+call cursor(42,17)"),
            ("nano", "+42"),
            ("emacs", "+42"),
        ] {
            assert_eq!(
                editor_arguments(OsStr::new(editor), file, Some(wide)).0[0],
                OsString::from(expected),
            );
        }
        assert_eq!(
            editor_arguments(OsStr::new("code --wait"), file, Some(wide)).0[1],
            OsString::from("/tmp/robot 'test;$.yaml:42:12"),
        );
        for (editor, pos) in [
            ("unknown-editor", Some(position)),
            ("vim && echo hi", Some(position)),
            ("nano", None),
        ] {
            let (args, positioned) = editor_arguments(OsStr::new(editor), file, pos);
            assert!(!positioned);
            assert_eq!(args, vec![file.as_os_str().to_owned()]);
        }
    }

    #[test]
    fn parameter_details_distinguish_absence_and_not_set_and_bound_large_values() {
        let mut row = entry("unset", Status::LiveOnly);
        row.file = None;
        row.live = Some(Field {
            kind: "not_set",
            value: String::new(),
        });
        let text = detail_text(&row, false);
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
    fn rejected_detail_plan_stays_open_and_allows_retry() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.finish_refresh(Ok(vec![entry("gain", Status::Different)]));
        app.handle(key(KeyCode::Enter));
        assert!(
            app.handle(key(KeyCode::Char('s')))
                == Action::Prepare(Direction::Save, Scope::Parameter("gain".into()))
        );
        app.finish_prepare(Err(("unsupported edit".into(), false)));
        assert!(display(&mut app, 110, 24).contains("Plan rejected; no write: unsupported edit"));
        assert!(app.panel.is_some());
        assert!(!app.must_refresh);
        assert!(
            app.handle(key(KeyCode::Char('a')))
                == Action::Prepare(Direction::Apply, Scope::Parameter("gain".into()))
        );
        app.finish_prepare(Err(("mode changed".into(), true)));
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::None);
        assert!(app.handle(key(KeyCode::Char('r'))) == Action::Refresh);
        assert!(app.panel.is_none());
    }

    #[test]
    fn no_write_shortcut_without_snapshot_or_while_busy() {
        let mut app = App::new();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(app.handle(key(KeyCode::Char('a'))) == Action::None);
        assert!(app.handle(key(KeyCode::Char('e'))) == Action::Edit);
        app.finish_refresh(Ok(vec![entry("a", Status::Different)]));
        assert!(
            app.handle(key(KeyCode::Char('a'))) == Action::Prepare(Direction::Apply, Scope::All)
        );
        assert!(
            app.handle(key(KeyCode::Char('s'))) == Action::Prepare(Direction::Save, Scope::All)
        );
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
    fn shell_prompt_is_explicit_editable_and_isolated() {
        let mut app = App::new();
        app.finish_refresh(Ok(vec![entry("gain", Status::Different)]));
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        assert!(app.handle(key(KeyCode::Char(':'))) == Action::None);
        assert!(display(&mut app, 110, 26).contains("Shell command"));
        // q and a/s are literal characters while typing, never TUI actions.
        for ch in "cat q".chars() {
            assert!(app.handle(key(KeyCode::Char(ch))) == Action::None);
        }
        app.handle(key(KeyCode::Left));
        app.handle(key(KeyCode::Char('x')));
        app.handle(key(KeyCode::Delete));
        assert_eq!(app.shell.as_ref().unwrap().text(), "cat x");
        app.shell.as_mut().unwrap().insert("\nexit");
        assert_eq!(app.shell.as_ref().unwrap().text(), "cat x");
        assert!(
            app.handle(KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key(KeyCode::Enter)
            }) == Action::None
        );
        assert!(app.handle(key(KeyCode::Esc)) == Action::None);
        assert!(app.shell.is_none());
        assert!(!app.must_refresh);
        app.handle(key(KeyCode::Char(':')));
        assert!(app.handle(key(KeyCode::Enter)) == Action::None);
        app.handle(key(KeyCode::Char(':')));
        app.shell.as_mut().unwrap().insert("printf ok");
        assert!(app.handle(key(KeyCode::Enter)) == Action::Shell("printf ok".into()));
        assert!(app.must_refresh);
        assert!(app.shell.is_none());
        app.busy = Some(Job::Prepare(Direction::Apply));
        assert!(app.handle(key(KeyCode::Char(':'))) == Action::None);
        assert!(app.shell.is_none());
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
    fn preview_warning_is_highlighted() {
        let text = preview_text("Warning: Array resizing may remove item comments.");
        let style = text.lines[0].style;
        assert_eq!(style.fg, Some(Color::Yellow));
        assert!(style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn confirmation_dialog_preserves_background_and_uses_available_space() {
        let screen = Rect::new(0, 0, 110, 26);
        let description = "File: robot.yaml\nNode: /robot/controller\ngain: 1.0 → 2.0";
        let area = confirmation_area(screen, description);
        assert!(area.x > 0 && area.y > 0);
        assert!(area.right() < screen.right() && area.bottom() < screen.bottom());
        assert!(area.width >= 80 && area.height >= 8);
        let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
        let mut scroll = PanelScroll::default();
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new("Background comparison"), screen);
                frame
                    .buffer_mut()
                    .set_style(screen, Style::default().add_modifier(Modifier::DIM));
                frame.render_widget(Clear, area);
                render_plan(
                    frame,
                    area,
                    Direction::Save,
                    1,
                    false,
                    description,
                    &mut scroll,
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].symbol(), "B");
        assert!(buffer[(0, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(buffer[(area.x, area.y)].symbol(), "╭");
        assert_eq!(buffer[(area.x, area.y)].fg, FILE_COLOR);
        assert!(!buffer[(area.x, area.y)].modifier.contains(Modifier::DIM));
        assert_eq!(scroll.max, 0);
        let long = "Review all shared definitions\n".repeat(200);
        let large = confirmation_area(screen, &long);
        assert!(large.height > area.height && large.height < screen.height);
        for small in [Rect::new(0, 0, 40, 5), Rect::new(0, 0, 60, 8)] {
            assert_eq!(confirmation_area(small, &long), small);
        }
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
                .draw(|frame| {
                    let area = frame.area();
                    render_plan(frame, area, Direction::Save, 2, false, &description, scroll);
                })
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
        assert!(start.starts_with("╭─CONFIRM Save:"));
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
        assert!(screen.starts_with("╭─All parameters (5)"));
        assert!(screen.contains("1 of 5─╯"));
        app.handle(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert!(display(&mut app, 100, 24).contains("2 of 5─╯"));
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
