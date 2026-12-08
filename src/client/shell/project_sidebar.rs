use super::*;
use crate::api::schema::TerminalExecution;
use crate::client::project_source::{SourceView, Worker};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fold {
    Project(usize),
    Supervisor(usize),
    Others,
}

#[derive(Default)]
pub(super) struct ProjectsSidebar {
    pub(super) open: bool,
    source: SourceView,
    rows: Vec<(String, Option<Fold>)>,
    worker_targets: HashMap<usize, TerminalExecution>,
    stale_label: String,
    project_folded: HashSet<String>,
    supervisor_folded: HashSet<String>,
    show_others: bool,
    scroll: usize,
}

fn display(text: &str) -> String {
    text.chars().take(160).map(|ch| {
        if ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else {
            ch
        }
    }).collect()
}

fn branch(last: bool) -> &'static str {
    if last {
        "└─ "
    } else {
        "├─ "
    }
}

fn worker_row(worker: &Worker, indent: &str, last: bool) -> String {
    let status = worker.live_status.as_deref().unwrap_or("live");
    let machine = worker.machine.as_deref().map(display).unwrap_or_default();
    format!(
        "{indent}{}● #{} {machine} · {}",
        branch(last),
        worker.attempt_number,
        display(status)
    )
}

impl ProjectsSidebar {
    pub(super) fn update(&mut self, source: SourceView) {
        if self.source.snapshot().map(|snapshot| snapshot.identity())
            != source.snapshot().map(|snapshot| snapshot.identity())
        {
            self.project_folded.clear();
            self.supervisor_folded.clear();
            self.scroll = 0;
        }
        if let SourceView::Online(snapshot) = &source {
            let present: HashSet<_> = snapshot
                .projects
                .iter()
                .map(|p| p.project_id.as_str())
                .collect();
            self.project_folded
                .retain(|id| present.contains(id.as_str()));
            self.supervisor_folded
                .retain(|id| present.contains(id.as_str()));
        }
        if let SourceView::Stale(snapshot) = &source {
            self.stale_label = format!(" Stale · {}", display(&snapshot.source_updated_at));
        }
        self.source = source;
        self.rebuild_rows();
    }

    fn status(&self) -> Option<&str> {
        match self.source {
            SourceView::Disabled => Some(" No project source configured"),
            SourceView::Invalid => Some(" Check project-view.toml"),
            SourceView::Unavailable => Some(" Project source unavailable"),
            SourceView::Stale(_) => Some(&self.stale_label),
            SourceView::Online(_) if self.rows.is_empty() => Some(" No live Workers"),
            SourceView::Online(_) => None,
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.worker_targets.clear();
        let SourceView::Online(snapshot) = &self.source else {
            return;
        };
        for (project_index, project) in snapshot.projects.iter().enumerate() {
            let mut workers = HashMap::<&str, Vec<(&Worker, &TerminalExecution)>>::new();
            for worker in &project.workers {
                if worker.state == "live" {
                    if let Some(execution) = &worker.execution {
                        workers
                            .entry(&worker.task_id)
                            .or_default()
                            .push((worker, execution));
                    }
                }
            }
            if workers.is_empty() {
                continue;
            }
            let project_folded = self.project_folded.contains(&project.project_id);
            let project_marker = if project_folded { '▸' } else { '▾' };
            self.rows.push((
                format!(
                    " {project_marker} {} · {}",
                    display(&project.name),
                    display(&project.state)
                ),
                Some(Fold::Project(project_index)),
            ));
            if project_folded {
                continue;
            }
            let supervisor_folded = self.supervisor_folded.contains(&project.project_id);
            let supervisor_marker = if supervisor_folded { '▸' } else { '▾' };
            self.rows.push((
                format!(
                    " └─ {supervisor_marker} {} · Supervisor",
                    display(&project.supervisor.name)
                ),
                Some(Fold::Supervisor(project_index)),
            ));
            if supervisor_folded {
                continue;
            }
            let tasks = project
                .tasks
                .iter()
                .filter(|task| workers.contains_key(task.task_id.as_str()))
                .collect::<Vec<_>>();
            let has_ungrouped_workers = workers.len() > tasks.len();
            for (index, task) in tasks.iter().enumerate() {
                let last = index + 1 == tasks.len() && !has_ungrouped_workers;
                let marker = match task.state.as_str() {
                    "done" => '✓',
                    "failed" => '×',
                    "working" => '◐',
                    _ => '○',
                };
                self.rows.push((
                    format!(
                        "    {}{marker} {} · {}",
                        branch(last),
                        display(&task.name),
                        display(&task.state)
                    ),
                    None,
                ));
                if let Some(attempts) = workers.remove(task.task_id.as_str()) {
                    let indent = if last { "       " } else { "    │  " };
                    for (index, (worker, execution)) in attempts.iter().enumerate() {
                        self.worker_targets
                            .insert(self.rows.len(), (*execution).clone());
                        self.rows.push((
                            worker_row(worker, indent, index + 1 == attempts.len()),
                            None,
                        ));
                    }
                }
            }
            if !workers.is_empty() {
                self.rows
                    .push(("    └─ Workers without a Task".into(), None));
                let mut ungrouped = project
                    .workers
                    .iter()
                    .filter_map(|worker| {
                        (worker.state == "live" && workers.contains_key(worker.task_id.as_str()))
                            .then_some(worker)
                            .zip(worker.execution.as_ref())
                    })
                    .peekable();
                while let Some((worker, execution)) = ungrouped.next() {
                    self.worker_targets
                        .insert(self.rows.len(), execution.clone());
                    let text = worker_row(worker, "       ", ungrouped.peek().is_none());
                    self.rows
                        .push((format!("{text} · {}", worker.task_id), None));
                }
            }
        }
    }

    pub(super) fn toggle_fold(&mut self, fold: Fold) {
        let (index, folded) = match fold {
            Fold::Project(index) => (index, &mut self.project_folded),
            Fold::Supervisor(index) => (index, &mut self.supervisor_folded),
            Fold::Others => {
                self.show_others = !self.show_others;
                return;
            }
        };
        let SourceView::Online(snapshot) = &self.source else {
            return;
        };
        if let Some(project) = snapshot.projects.get(index) {
            if !folded.remove(&project.project_id) {
                folded.insert(project.project_id.clone());
            }
            self.rebuild_rows();
        }
    }
}

pub(super) fn render_header(
    buffer: &mut Buffer,
    area: Rect,
    title: &str,
    can_switch: bool,
    palette: &Palette,
    hits: &mut ShellHitMap,
) {
    if area.is_empty() {
        return;
    }
    let switch_width = if can_switch && area.width >= 14 { 6 } else { 0 };
    let title_width = area.width - switch_width;
    let title = if title_width >= 9 {
        title
    } else {
        title.trim_start()
    };
    render::put_text(
        buffer,
        area.x,
        area.y,
        title_width,
        title,
        Style::default()
            .fg(palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );
    if switch_width > 0 {
        hits.project_switch = Rect::new(area.right() - switch_width, area.y, switch_width, 1);
        render::put_text(
            buffer,
            hits.project_switch.x,
            area.y,
            switch_width,
            "[View]",
            Style::default().fg(palette.overlay0),
        );
    }
}

pub(super) fn render_sidebar(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: Option<&ClientShellSnapshot>,
    config: &ClientShellConfig,
    state: &mut render::ShellRenderState<'_>,
    hits: &mut ShellHitMap,
) {
    if area.is_empty() {
        return;
    }
    let palette = &config.palette;
    render::render_sidebar_background(buffer, area, palette);
    let (upper, detail) = crate::ui::expanded_sidebar_sections(area, state.sidebar_section_split);
    hits.sidebar_divider = Rect::new(area.right() - 1, area.y, 1, area.height);
    hits.sidebar_section_divider =
        crate::ui::sidebar_section_divider_rect(area, state.sidebar_section_split);
    render_header(
        buffer,
        upper,
        " Projects",
        config.mouse_capture,
        palette,
        hits,
    );
    let mut body = Rect::new(
        upper.x,
        upper.y.saturating_add(1),
        upper.width,
        upper.height.saturating_sub(2),
    );
    if let Some(status) = state.projects.status().filter(|_| !body.is_empty()) {
        render::put_text(
            buffer,
            body.x,
            body.y,
            body.width,
            status,
            Style::default().fg(palette.overlay0),
        );
        body.y += 1;
        body.height -= 1;
    }
    if !body.is_empty() {
        // Project snapshots have no verified workspace binding yet.
        let sources = state.endpoints.iter().filter_map(|endpoint| {
            let source = if &endpoint.endpoint_id == state.active_endpoint_id {
                snapshot.or(endpoint.snapshot.as_deref())
            } else {
                endpoint.snapshot.as_deref()
            }?;
            (!source.workspaces.is_empty()).then_some((endpoint.label.as_str(), &source.workspaces))
        });
        let has_others = sources.clone().next().is_some();
        let show_others = has_others && state.projects.show_others;
        let others_heading = if show_others {
            " ▾ Others"
        } else {
            " ▸ Others"
        };
        let other_count = if show_others {
            1 + sources
                .clone()
                .map(|(_, workspaces)| workspaces.len())
                .sum::<usize>()
        } else {
            0
        };
        hits.project_body = body;
        let row_count = state.projects.rows.len() + usize::from(has_others) + other_count;
        hits.project_max_scroll = row_count.saturating_sub(usize::from(body.height));
        let start = state.projects.scroll.min(hits.project_max_scroll);
        let rows = state
            .projects
            .rows
            .iter()
            .map(|(text, fold)| (text.as_str(), None, *fold))
            .chain(has_others.then_some((others_heading, None, Some(Fold::Others))))
            .chain(show_others.then_some(("    No verified Project link", None, None)))
            .chain(
                sources
                    .filter(|_| show_others)
                    .flat_map(|(machine, workspaces)| {
                        workspaces
                            .iter()
                            .map(move |workspace| (workspace.label.as_str(), Some(machine), None))
                    }),
            );
        for (index, (text, machine, fold)) in rows.enumerate().skip(start).take(body.height.into())
        {
            let y = body.y + (index - start) as u16;
            let other;
            let text = if let Some(machine) = machine {
                other = format!(
                    " {}{} · {}",
                    branch(index + 1 == row_count),
                    display(text),
                    display(machine)
                );
                &other
            } else {
                text
            };
            let clipped;
            let text = if render::display_width(text) > body.width {
                clipped = crate::ui::truncate_end(text, usize::from(body.width));
                clipped.as_str()
            } else {
                text
            };
            let worker_target = state
                .projects
                .worker_targets
                .get(&index)
                .and_then(|execution| {
                    execution_endpoint(state.endpoints, execution)
                        .map(|endpoint| (endpoint, execution))
                });
            let style = if fold.is_some() {
                Style::default().fg(palette.accent)
            } else if worker_target.is_some() {
                Style::default()
                    .fg(palette.text)
                    .add_modifier(Modifier::UNDERLINED)
            } else {
                Style::default().fg(palette.text)
            };
            render::put_text(buffer, body.x, y, body.width, text, style);
            let hit = Rect::new(body.x, y, body.width, 1);
            if let Some(fold) = fold {
                hits.project_folds.push((hit, fold));
            } else if let Some((endpoint, execution)) = worker_target {
                hits.project_workers
                    .push((hit, endpoint.clone(), execution.clone()));
            }
        }
    }
    if config.mouse_capture && upper.height >= 2 {
        let attention = snapshot.is_some_and(super::global_menu::global_menu_attention);
        let width = (if attention { 8 } else { 6 }).min(upper.width);
        let footer_y = upper.bottom() - 1;
        hits.global_launcher = Rect::new(upper.right() - width, footer_y, width, 1);
        render::put_right_text(
            buffer,
            upper,
            footer_y,
            if attention { "● menu" } else { "menu" },
            Style::default().fg(if attention {
                palette.accent
            } else {
                palette.overlay0
            }),
        );
    }
    if let Some(snapshot) = snapshot.filter(|_| state.endpoints.len() == 1) {
        super::agent_sidebar::render_agent_panel(
            buffer,
            detail,
            snapshot,
            config,
            state.agent_scroll,
            state.agent_sections_folded,
            hits,
        );
    } else {
        super::endpoint_agents::render_expanded(
            buffer,
            detail,
            snapshot.and_then(|s| s.agent_view_label.as_deref()),
            state.endpoints,
            state.active_endpoint_id,
            config,
            state.agent_scroll,
            state.agent_sections_folded,
            hits,
        );
    }
    hits.sidebar_toggle = Rect::new(
        area.right().saturating_sub(2),
        area.bottom() - 1,
        u16::from(area.width > 1),
        1,
    );
    render::put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "«",
        Style::default().fg(palette.overlay0),
    );
}

fn execution_endpoint<'a>(
    endpoints: &'a [ClientShellEndpoint],
    execution: &TerminalExecution,
) -> Option<&'a ClientEndpointId> {
    let available = |endpoint: &&ClientShellEndpoint| {
        endpoint.status == ClientEndpointStatus::Online
            && endpoint
                .methods
                .as_ref()
                .is_some_and(|methods| methods.contains("pane.focus_execution"))
    };
    endpoints.iter().filter(available).find(|endpoint| {
        matches!(&endpoint.endpoint_id, ClientEndpointId::Hc(key) if key.core_id == execution.owner_core_id)
    }).or_else(|| endpoints.iter().filter(available).find(|endpoint| endpoint.endpoint_id.is_local()))
      .map(|endpoint| &endpoint.endpoint_id)
}

impl ClientShellState {
    pub(in crate::client) fn update_project_source(&mut self, source: SourceView) -> bool {
        self.projects.update(source);
        self.projects.open && !self.sidebar_collapsed && !self.mobile_layout_active()
    }

    pub(super) fn toggle_projects(&mut self) {
        self.projects.open = !self.projects.open;
    }

    pub(super) fn project_mouse(
        &mut self,
        mouse: MouseEvent,
        outcome: &mut ClientShellInput,
    ) -> bool {
        if !self.config.mouse_capture {
            return false;
        }
        let point = (mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && contains(self.hits.project_switch, point)
        {
            self.toggle_projects();
            outcome.repaint = true;
            return true;
        }
        if !contains(self.hits.project_body, point) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let start = self.projects.scroll.min(self.hits.project_max_scroll);
                self.projects.scroll = if mouse.kind == MouseEventKind::ScrollDown {
                    (start + self.config.mouse_scroll_lines).min(self.hits.project_max_scroll)
                } else {
                    start.saturating_sub(self.config.mouse_scroll_lines)
                };
                outcome.repaint |= self.projects.scroll != start;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, fold)) = self
                    .hits
                    .project_folds
                    .iter()
                    .find(|(rect, _)| contains(*rect, point))
                {
                    self.projects.toggle_fold(*fold);
                    outcome.repaint = true;
                } else if matches!(self.projects.source, SourceView::Online(_)) {
                    if let Some((_, endpoint, execution)) = self
                        .hits
                        .project_workers
                        .iter()
                        .find(|(rect, _, execution)| {
                            contains(*rect, point)
                                && self
                                    .projects
                                    .worker_targets
                                    .values()
                                    .any(|target| target == execution)
                        })
                        .cloned()
                    {
                        self.focus_or_activate(
                            endpoint,
                            ClientEndpointFocusTarget::Execution(execution),
                            outcome,
                        );
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
