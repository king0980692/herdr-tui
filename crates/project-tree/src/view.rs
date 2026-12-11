//! Client presentation: rows, drawing and pointer handling. `render` never
//! mutates state; `on_mouse` is the only writer and works from the last `Hits`.

use crate::model::{Entry, Model, Status, TerminalRef};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::collections::HashSet;

/// What a row does when clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowTarget {
    /// Fold or unfold a group (key is stable across refreshes).
    Fold(String),
    Terminal(TerminalRef),
    /// Show or hide idle runs.
    ShowIdle,
}

/// Neutral intents for the host to carry out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Bring this terminal forward (herdr-tui: focus the pane running it).
    Focus(TerminalRef),
    /// The pointer moved onto another terminal row, or off all of them.
    Hover(Option<TerminalRef>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Text,
    Dim,
    Accent,
    Status(Status),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub spans: Vec<(String, Role)>,
    pub target: Option<RowTarget>,
    /// Shown in the footer while the pointer is on this row.
    pub detail: String,
    /// A terminal row that a click acts on.
    pub clickable: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub text: Color,
    pub dim: Color,
    pub accent: Color,
    pub working: Color,
    pub blocked: Color,
    pub idle: Color,
    pub done: Color,
    pub hover: Color,
    pub selected: Color,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            text: Color::Rgb(205, 214, 244),
            dim: Color::Rgb(127, 132, 156),
            accent: Color::Rgb(137, 180, 250),
            working: Color::Rgb(249, 226, 175),
            blocked: Color::Rgb(243, 139, 168),
            idle: Color::Rgb(166, 227, 161),
            done: Color::Rgb(148, 226, 213),
            hover: Color::Rgb(49, 50, 68),
            selected: Color::Rgb(69, 71, 90),
        }
    }
}

/// TUI-only state.
#[derive(Debug, Default, Clone)]
pub struct ViewState {
    /// Groups whose fold differs from their default.
    toggled: HashSet<String>,
    pub show_idle: bool,
    pub scroll: usize,
    /// Last pointer position; the hovered row is whatever is under it.
    pub pointer: Option<(u16, u16)>,
    hovered: Option<TerminalRef>,
    pub selected: Option<TerminalRef>,
    /// Hosts that focus by hc execution set this: terminals without one are
    /// shown and hoverable but not clickable.
    pub require_execution: bool,
}

impl ViewState {
    /// For hosts that act on a terminal only through its hc execution.
    pub fn requiring_execution() -> Self {
        Self {
            require_execution: true,
            ..Self::default()
        }
    }

    fn open(&self, key: &str) -> bool {
        // Run extras and per-machine lists start folded; everything else open.
        let default_open = !(key.starts_with("x:") || key.starts_with("m:"));
        default_open ^ self.toggled.contains(key)
    }

    pub fn toggle(&mut self, key: &str) {
        if !self.toggled.remove(key) {
            self.toggled.insert(key.to_string());
        }
    }
}

/// Strip control and bidi characters from hc-supplied text.
fn clean(text: &str) -> String {
    text.chars()
        .take(160)
        .map(|ch| {
            if ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn marker(open: bool) -> &'static str {
    if open {
        "▾ "
    } else {
        "▸ "
    }
}

fn status_glyph(status: Status) -> &'static str {
    match status {
        Status::Working => "◐ ",
        Status::Blocked => "! ",
        Status::Idle => "○ ",
        Status::Done => "✓ ",
        Status::None => "· ",
    }
}

fn detail(entry: &Entry) -> String {
    let mut parts = vec![clean(&entry.target.route), clean(&entry.program)];
    if !entry.status_text.is_empty() {
        parts.push(clean(&entry.status_text));
    }
    if !entry.title.is_empty() {
        parts.push(clean(&entry.title));
    }
    parts.push(clean(&entry.cwd));
    parts.join(" · ")
}

fn fold(spans: Vec<(String, Role)>, key: String, detail: String) -> Row {
    Row {
        spans,
        target: Some(RowTarget::Fold(key)),
        detail,
        clickable: true,
    }
}

/// Nerd Font icon for agents that have one.
pub(crate) fn agent_icon(program: &str) -> Option<&'static str> {
    match program {
        // An extra space after the claude icon, per user request.
        p if p == "claude" || p.starts_with("claude-") => Some("\u{ec82} "),
        p if p == "pi" || p.starts_with("pi-") => Some("\u{e22c}"),
        _ => None,
    }
}

/// `label` names the row (task, workspace); the program shows as its icon, or
/// by name when it has none.
fn terminal_row(
    indent: &str,
    label: Option<String>,
    entry: &Entry,
    here: bool,
    require_execution: bool,
) -> Row {
    let program = clean(&entry.program);
    let text = match (agent_icon(&entry.program), label) {
        (Some(icon), Some(label)) => format!("{icon} {label}"),
        (Some(icon), None) => format!("{icon} {program}"),
        (None, Some(label)) => format!("{label} {program}"),
        (None, None) => program,
    };
    let mut spans = vec![
        (indent.to_string(), Role::Dim),
        (
            status_glyph(entry.status).to_string(),
            Role::Status(entry.status),
        ),
        (text, Role::Text),
    ];
    let place = if here {
        entry.target.address.clone()
    } else {
        entry.target.route.clone()
    };
    spans.push((format!(" · {}", clean(&place)), Role::Dim));
    let clickable = !require_execution || entry.execution.is_some();
    Row {
        spans,
        target: Some(RowTarget::Terminal(entry.target.clone())),
        detail: detail(entry),
        clickable,
    }
}

/// Flatten the model into rows under the current folds.
pub fn rows(model: &Model, state: &ViewState) -> Vec<Row> {
    let mut out = Vec::new();
    let mut idle = 0;
    for project in &model.projects {
        let shown: Vec<_> = project
            .runs
            .iter()
            .filter(|r| state.show_idle || r.live())
            .collect();
        idle += project.runs.len() - shown.len();
        if shown.is_empty() {
            continue;
        }
        let key = format!("p:{}", project.name);
        let open = state.open(&key);
        let live = shown.iter().filter(|r| r.live()).count();
        out.push(fold(
            vec![
                (marker(open).into(), Role::Accent),
                (clean(&project.name), Role::Accent),
                (format!("  {live} live"), Role::Dim),
            ],
            key,
            format!(
                "project {} · {} runs shown",
                clean(&project.name),
                shown.len()
            ),
        ));
        if !open {
            continue;
        }
        for run in shown {
            let key = format!("r:{}", run.key);
            let open = state.open(&key);
            let status = if run.live() {
                Status::Working
            } else {
                Status::Done
            };
            out.push(fold(
                vec![
                    ("  ".into(), Role::Dim),
                    (marker(open).into(), Role::Accent),
                    (status_glyph(status).into(), Role::Status(status)),
                    (clean(&run.name), Role::Text),
                    (format!("  {} workers", run.workers.len()), Role::Dim),
                ],
                key,
                format!("run {} · key {}", clean(&run.name), run.key),
            ));
            if !open {
                continue;
            }
            match &run.supervisor {
                Some(sup) => out.push(terminal_row(
                    "    ",
                    Some("supervisor".into()),
                    sup,
                    false,
                    state.require_execution,
                )),
                None => out.push(Row {
                    spans: vec![
                        ("    ".into(), Role::Dim),
                        ("no supervisor terminal".into(), Role::Dim),
                    ],
                    target: None,
                    detail: String::new(),
                    clickable: false,
                }),
            }
            let last = run.workers.len();
            for (i, worker) in run.workers.iter().enumerate() {
                let branch = if i + 1 == last && run.extras.is_empty() {
                    "    └─ "
                } else {
                    "    ├─ "
                };
                let attempt = worker.attempt.map(|a| format!(" #{a}")).unwrap_or_default();
                let label = format!("{}{attempt}", clean(&worker.task));
                out.push(terminal_row(
                    branch,
                    Some(label),
                    &worker.entry,
                    false,
                    state.require_execution,
                ));
            }
            if !run.extras.is_empty() {
                let key = format!("x:{}", run.key);
                let open = state.open(&key);
                out.push(fold(
                    vec![
                        ("    └─ ".into(), Role::Dim),
                        (marker(open).into(), Role::Dim),
                        (format!("{} shells/viewers", run.extras.len()), Role::Dim),
                    ],
                    key,
                    "terminals in the run's work dir that are not Workers".into(),
                ));
                if open {
                    for extra in &run.extras {
                        out.push(terminal_row(
                            "         ",
                            None,
                            extra,
                            false,
                            state.require_execution,
                        ));
                    }
                }
            }
        }
    }
    if idle > 0 || state.show_idle {
        let text = if state.show_idle {
            "hide idle runs".to_string()
        } else {
            format!(
                "{idle} idle run{} hidden · show",
                if idle == 1 { "" } else { "s" }
            )
        };
        out.push(Row {
            spans: vec![("  ".into(), Role::Dim), (text, Role::Dim)],
            target: Some(RowTarget::ShowIdle),
            detail:
                "runs whose supervisor terminal is open but not working and that have no Workers"
                    .into(),
            clickable: true,
        });
    }
    let total: usize = model.others.iter().map(|m| m.terminals.len()).sum();
    let open = state.open("o");
    out.push(fold(
        vec![
            (marker(open).into(), Role::Accent),
            ("Other terminals".into(), Role::Accent),
            (format!("  {total}"), Role::Dim),
        ],
        "o".into(),
        "live hc terminals outside any Supervisor Run".into(),
    ));
    if open {
        for group in &model.others {
            let key = format!("m:{}", group.machine);
            let open = state.open(&key);
            let agents = group.terminals.iter().filter(|e| e.agent).count();
            out.push(fold(
                vec![
                    ("  ".into(), Role::Dim),
                    (marker(open).into(), Role::Accent),
                    (clean(&group.machine), Role::Text),
                    (
                        format!("  {} · {agents} agents", group.terminals.len()),
                        Role::Dim,
                    ),
                ],
                key,
                format!("machine {}", clean(&group.machine)),
            ));
            if open {
                for entry in &group.terminals {
                    out.push(terminal_row(
                        "    ",
                        entry.space.as_deref().map(clean),
                        entry,
                        true,
                        state.require_execution,
                    ));
                }
            }
        }
    }
    out
}

/// Where the last frame put things; `on_mouse` reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hits {
    pub area: Rect,
    pub body: Rect,
    pub scroll: usize,
    pub max_scroll: usize,
    /// Targets of the visible rows, top to bottom, and whether a click acts.
    pub targets: Vec<Option<(RowTarget, bool)>>,
}

impl Hits {
    /// The row target under a point, and whether clicking it acts.
    pub fn target_at(&self, (column, row): (u16, u16)) -> Option<(&RowTarget, bool)> {
        let body = self.body;
        if column < body.x || column >= body.right() || row < body.y || row >= body.bottom() {
            return None;
        }
        let (target, clickable) = self.targets.get(usize::from(row - body.y))?.as_ref()?;
        Some((target, *clickable))
    }
}

fn style(role: Role, palette: &Palette) -> Style {
    let fg = match role {
        Role::Text => palette.text,
        Role::Dim => palette.dim,
        Role::Accent => palette.accent,
        Role::Status(Status::Working) => palette.working,
        Role::Status(Status::Blocked) => palette.blocked,
        Role::Status(Status::Idle) => palette.idle,
        Role::Status(Status::Done) => palette.done,
        Role::Status(Status::None) => palette.dim,
    };
    Style::default().fg(fg)
}

/// Draw `rows` (from [`rows`], cached by the host until the model or a fold
/// changes) into `area` with a two-line detail footer. Pure: reads state only.
pub fn render(
    rows: &[Row],
    state: &ViewState,
    area: Rect,
    buffer: &mut Buffer,
    palette: &Palette,
) -> Hits {
    let footer = if area.height >= 4 { 2 } else { 0 };
    let body = Rect {
        height: area.height - footer,
        ..area
    };
    let max_scroll = rows.len().saturating_sub(usize::from(body.height));
    let scroll = state.scroll.min(max_scroll);
    let pointed = state
        .pointer
        .filter(|&(c, r)| c >= body.x && c < body.right() && r >= body.y && r < body.bottom());
    let mut targets = Vec::new();
    let mut hovered_detail = None;
    for (offset, row) in rows
        .iter()
        .skip(scroll)
        .take(usize::from(body.height))
        .enumerate()
    {
        let y = body.y + offset as u16;
        let line_area = Rect {
            y,
            height: 1,
            ..body
        };
        let hovered = pointed.is_some_and(|(_, r)| r == y) && row.target.is_some();
        let selected = matches!(&row.target, Some(RowTarget::Terminal(t)) if state.selected.as_ref() == Some(t));
        let mut base = Style::default();
        if selected {
            base = base.bg(palette.selected);
        }
        if hovered {
            base = base.bg(palette.hover);
            hovered_detail = Some(row.detail.as_str());
        }
        buffer.set_style(line_area, base);
        let clickable = row.clickable && matches!(row.target, Some(RowTarget::Terminal(_)));
        let spans: Vec<Span> = row
            .spans
            .iter()
            .map(|(text, role)| {
                let mut s = style(*role, palette).patch(base);
                if hovered && clickable && *role == Role::Text {
                    s = s.add_modifier(Modifier::UNDERLINED);
                }
                Span::styled(text.as_str(), s)
            })
            .collect();
        buffer.set_line(body.x, y, &Line::from(spans), body.width);
        targets.push(row.target.clone().map(|t| (t, row.clickable)));
    }
    if footer > 0 {
        let rule = "─".repeat(usize::from(area.width));
        buffer.set_string(
            area.x,
            body.bottom(),
            &rule,
            Style::default().fg(palette.dim),
        );
        let text = hovered_detail.map(str::to_string).unwrap_or_else(|| {
            if max_scroll > 0 {
                format!("{}/{} · scroll for more", scroll + 1, max_scroll + 1)
            } else {
                "hover for details · click to focus".into()
            }
        });
        buffer.set_line(
            area.x,
            body.bottom() + 1,
            &Line::styled(text, Style::default().fg(palette.dim)),
            area.width,
        );
    }
    Hits {
        area,
        body,
        scroll,
        max_scroll,
        targets,
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct MouseOutcome {
    /// Whether the handler took the event.
    pub handled: bool,
    pub repaint: bool,
    /// Folds or the idle filter changed: rebuild cached rows.
    pub rows_changed: bool,
    pub action: Option<Action>,
}

/// Apply a pointer event against the last frame's `Hits`.
pub fn on_mouse(
    state: &mut ViewState,
    hits: &Hits,
    mouse: MouseEvent,
    scroll_lines: usize,
) -> MouseOutcome {
    let point = (mouse.column, mouse.row);
    let inside = point.0 >= hits.area.x
        && point.0 < hits.area.right()
        && point.1 >= hits.area.y
        && point.1 < hits.area.bottom();
    let mut out = MouseOutcome::default();
    match mouse.kind {
        MouseEventKind::Moved | MouseEventKind::Drag(_) => {
            let pointer = inside.then_some(point);
            let row_before = state.pointer.map(|p| p.1);
            state.pointer = pointer;
            out.repaint = row_before != pointer.map(|p| p.1);
            let hovered = match hits.target_at(point) {
                Some((RowTarget::Terminal(t), _)) if inside => Some(t.clone()),
                _ => None,
            };
            if hovered != state.hovered {
                state.hovered = hovered.clone();
                out.action = Some(Action::Hover(hovered));
            }
            out.handled = inside;
        }
        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if inside => {
            let start = hits.scroll;
            state.scroll = if mouse.kind == MouseEventKind::ScrollDown {
                (start + scroll_lines).min(hits.max_scroll)
            } else {
                start.saturating_sub(scroll_lines)
            };
            out.repaint = state.scroll != start;
            out.handled = true;
        }
        MouseEventKind::Down(MouseButton::Left) if inside => {
            out.handled = true;
            match hits.target_at(point).map(|(t, c)| (t.clone(), c)) {
                Some((RowTarget::Fold(key), _)) => {
                    state.toggle(&key);
                    out.repaint = true;
                    out.rows_changed = true;
                }
                Some((RowTarget::ShowIdle, _)) => {
                    state.show_idle = !state.show_idle;
                    out.repaint = true;
                    out.rows_changed = true;
                }
                Some((RowTarget::Terminal(_), false)) | None => {}
                Some((RowTarget::Terminal(target), true)) => {
                    state.selected = Some(target.clone());
                    out.repaint = true;
                    out.action = Some(Action::Focus(target));
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{classify, tests::fleet};
    use crossterm::event::KeyModifiers;

    fn frame(model: &Model, state: &ViewState) -> (Hits, Vec<String>) {
        let area = Rect::new(0, 0, 60, 20);
        let mut buffer = Buffer::empty(area);
        let hits = render(
            &rows(model, state),
            state,
            area,
            &mut buffer,
            &Palette::default(),
        );
        let lines = (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        (hits, lines)
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn row_of(lines: &[String], needle: &str) -> u16 {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not in {lines:#?}")) as u16
    }

    #[test]
    fn the_tree_shows_live_runs_and_hides_idle_ones_until_asked() {
        let model = classify(&fleet(), "leon");
        let mut state = ViewState::default();
        let (hits, lines) = frame(&model, &state);
        assert!(lines
            .iter()
            .any(|l| l.contains("spooky-author-identification")));
        assert!(lines
            .iter()
            .any(|l| l.contains("\u{e22c} stacked-style #1 ·")));
        assert!(!lines.iter().any(|l| l.contains("shop-10")));
        let idle = row_of(&lines, "1 idle run hidden");
        let out = on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 4, idle),
            3,
        );
        assert!(out.repaint && out.action.is_none());
        let (_, lines) = frame(&model, &state);
        assert!(lines.iter().any(|l| l.contains("shop-10")));
    }

    #[test]
    fn hovering_a_worker_reports_it_and_shows_its_details_then_clicking_focuses_it() {
        let model = classify(&fleet(), "leon");
        let mut state = ViewState::default();
        let (hits, lines) = frame(&model, &state);
        let y = row_of(&lines, "stacked-style");
        let out = on_mouse(&mut state, &hits, mouse(MouseEventKind::Moved, 10, y), 3);
        let worker = TerminalRef {
            machine: "t490s-wsl".into(),
            address: "t1nr".into(),
            route: "t490s-wsl/t1nr".into(),
        };
        assert_eq!(out.action, Some(Action::Hover(Some(worker.clone()))));
        let (hits, lines) = frame(&model, &state);
        assert!(
            lines
                .last()
                .is_some_and(|l| l.starts_with("t490s-wsl/t1nr · pi · working")),
            "{lines:#?}"
        );
        // Moving along the same row reports nothing new.
        assert_eq!(
            on_mouse(&mut state, &hits, mouse(MouseEventKind::Moved, 20, y), 3).action,
            None
        );
        let out = on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 20, y),
            3,
        );
        assert_eq!(out.action, Some(Action::Focus(worker.clone())));
        assert_eq!(state.selected, Some(worker));
        let out = on_mouse(&mut state, &hits, mouse(MouseEventKind::Moved, 70, 0), 3);
        assert_eq!(out.action, Some(Action::Hover(None)));
    }

    #[test]
    fn clicking_a_fold_row_hides_and_restores_its_children() {
        let model = classify(&fleet(), "leon");
        let mut state = ViewState::default();
        let (hits, lines) = frame(&model, &state);
        let run = row_of(&lines, "spooky-author-identification");
        on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 4, run),
            3,
        );
        let (hits, lines) = frame(&model, &state);
        assert!(!lines.iter().any(|l| l.contains("stacked-style")));
        on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 4, run),
            3,
        );
        let (_, lines) = frame(&model, &state);
        assert!(lines.iter().any(|l| l.contains("stacked-style")));
    }

    #[test]
    fn machine_lists_start_folded_and_their_terminals_are_clickable_once_open() {
        let model = classify(&fleet(), "leon");
        let mut state = ViewState::default();
        let (hits, lines) = frame(&model, &state);
        assert!(!lines.iter().any(|l| l.contains("\u{ec82}  COA")));
        let leon = row_of(&lines, "leon  2");
        on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 4, leon),
            3,
        );
        let (hits, lines) = frame(&model, &state);
        let y = row_of(&lines, "\u{ec82}  COA");
        let out = on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::Down(MouseButton::Left), 8, y),
            3,
        );
        assert!(
            matches!(out.action, Some(Action::Focus(t)) if t.route == "t2jw" && t.machine == "leon")
        );
    }

    #[test]
    fn claude_and_pi_show_their_nerd_font_icons_and_other_programs_their_name() {
        assert_eq!(agent_icon("claude-code"), Some("\u{ec82} "));
        assert_eq!(agent_icon("claude"), Some("\u{ec82} "));
        assert_eq!(agent_icon("pi"), Some("\u{e22c}"));
        assert_eq!(agent_icon("pi-bolt"), Some("\u{e22c}"));
        assert_eq!(agent_icon("codex"), None);
        assert_eq!(agent_icon("pipx"), None);
        let model = classify(&fleet(), "leon");
        let mut state = ViewState::default();
        state.toggle("m:leon");
        let (_, lines) = frame(&model, &state);
        assert!(
            lines.iter().any(|l| l.contains("\u{e22c} supervisor ·")),
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("○ sh · t3r8") || l.contains("· sh · t3r8")),
            "{lines:#?}"
        );
    }

    #[test]
    fn with_require_execution_only_terminals_with_an_execution_take_clicks() {
        let mut terminals = fleet();
        terminals[0].facts.insert("execution".into(), serde_json::json!({
            "owner_core_id": "m1", "terminal_address": "t1j1", "holder_instance": "h", "program_instance": "p"}));
        let model = classify(&terminals, "leon");
        let mut state = ViewState {
            require_execution: true,
            ..ViewState::default()
        };
        let (hits, lines) = frame(&model, &state);
        let worker = row_of(&lines, "stacked-style");
        let down = |y| mouse(MouseEventKind::Down(MouseButton::Left), 20, y);
        let out = on_mouse(&mut state, &hits, down(worker), 3);
        assert_eq!(out.action, None);
        assert!(matches!(
            on_mouse(
                &mut state,
                &hits,
                mouse(MouseEventKind::Moved, 20, worker),
                3
            )
            .action,
            Some(Action::Hover(Some(_)))
        ));
        let sup = row_of(&lines, "supervisor ·");
        assert!(
            matches!(on_mouse(&mut state, &hits, down(sup), 3).action, Some(Action::Focus(t)) if t.route == "mac-m1/t1j1")
        );
    }

    #[test]
    fn render_clamps_scroll_without_writing_state_and_scrolling_stays_in_range() {
        let model = classify(&fleet(), "leon");
        let mut state = ViewState {
            scroll: 99,
            ..ViewState::default()
        };
        let area = Rect::new(0, 0, 60, 6);
        let mut buffer = Buffer::empty(area);
        let hits = render(
            &rows(&model, &state),
            &state,
            area,
            &mut buffer,
            &Palette::default(),
        );
        assert_eq!(state.scroll, 99);
        assert_eq!(hits.scroll, hits.max_scroll);
        on_mouse(
            &mut state,
            &hits,
            mouse(MouseEventKind::ScrollDown, 1, 1),
            3,
        );
        assert_eq!(state.scroll, hits.max_scroll);
        on_mouse(&mut state, &hits, mouse(MouseEventKind::ScrollUp, 1, 1), 99);
        assert_eq!(state.scroll, 0);
    }
}
