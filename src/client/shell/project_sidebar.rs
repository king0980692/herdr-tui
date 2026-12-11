//! The Projects sidebar: hc's live terminals as Project → Supervisor Run →
//! Worker, drawn and hit-tested by the `project-tree` crate. Hover shows a
//! terminal's details; a click focuses the pane running it, or opens it in
//! the focused workspace when no pane does.

use super::*;
use crate::api::schema::TerminalExecution;
use crate::client::project_source::SourceView;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

pub(super) struct ProjectsSidebar {
    pub(super) open: bool,
    source: SourceView,
    model: project_tree::Model,
    view: project_tree::ViewState,
    rows: Vec<project_tree::Row>,
}

impl Default for ProjectsSidebar {
    fn default() -> Self {
        Self {
            open: false,
            source: SourceView::default(),
            model: project_tree::Model::default(),
            // Focus goes by hc execution identity; rows without one only hover.
            view: project_tree::ViewState::requiring_execution(),
            rows: Vec::new(),
        }
    }
}

fn tree_palette(palette: &Palette) -> project_tree::Palette {
    project_tree::Palette {
        text: palette.text,
        dim: palette.overlay0,
        accent: palette.accent,
        working: palette.yellow,
        blocked: palette.red,
        idle: palette.green,
        done: palette.teal,
        hover: palette.surface1,
        selected: palette.active_row_bg,
    }
}

impl ProjectsSidebar {
    pub(super) fn update(&mut self, source: SourceView) {
        if let SourceView::Online(inventory) = &source {
            self.model = project_tree::classify(&inventory.terminals, &inventory.here);
            self.rebuild_rows();
        }
        // While hc is unreachable the last tree stays, under a status line.
        self.source = source;
    }

    fn rebuild_rows(&mut self) {
        self.rows = project_tree::rows(&self.model, &self.view);
    }

    fn status(&self) -> Option<&'static str> {
        match &self.source {
            SourceView::Connecting if self.rows.is_empty() => Some(" Reading hc…"),
            SourceView::Unavailable(_) => Some(" hc unavailable"),
            _ => None,
        }
    }

    fn execution(&self, target: &project_tree::TerminalRef) -> Option<TerminalExecution> {
        let execution = self.model.find(target)?.execution.as_ref()?;
        Some(TerminalExecution {
            owner_core_id: execution.owner_core_id.clone(),
            terminal_address: execution.terminal_address.clone(),
            holder_instance: execution.holder_instance.clone(),
            program_instance: execution.program_instance.clone(),
        })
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
    hits.project_body = body;
    if !body.is_empty() {
        hits.project_tree = project_tree::render(
            &state.projects.rows,
            &state.projects.view,
            body,
            buffer,
            &tree_palette(palette),
        );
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

    /// Focus the pane running `execution`; the result handler opens it in
    /// the focused workspace when no pane does.
    fn focus_project_terminal(
        &mut self,
        execution: TerminalExecution,
        outcome: &mut ClientShellInput,
    ) {
        let Some(endpoint) = execution_endpoint(&self.endpoints, &execution).cloned() else {
            outcome.repaint |= self.push_endpoint_notice(
                ClientEndpointNoticeKind::Unsupported,
                "project-focus",
                "Terminal unavailable",
                "No connected server can show this terminal.",
            );
            return;
        };
        if endpoint == self.active_endpoint_id {
            self.push_endpoint_method_with_kind(
                crate::api::schema::Method::PaneFocusExecution(execution.clone()),
                PendingEndpointKind::ProjectFocus { execution },
                outcome,
            );
        } else {
            self.focus_or_activate(
                endpoint,
                ClientEndpointFocusTarget::Execution(execution),
                outcome,
            );
        }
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
        let inside = self.projects.open && contains(self.hits.project_body, point);
        if !inside {
            // Clear hover when the pointer leaves, but let others take the event.
            if self.projects.view.pointer.is_some()
                && matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Drag(_))
            {
                let out = project_tree::on_mouse(
                    &mut self.projects.view,
                    &self.hits.project_tree,
                    mouse,
                    0,
                );
                outcome.repaint |= out.repaint;
            }
            return false;
        }
        let out = project_tree::on_mouse(
            &mut self.projects.view,
            &self.hits.project_tree,
            mouse,
            self.config.mouse_scroll_lines,
        );
        outcome.repaint |= out.repaint;
        if out.rows_changed {
            self.projects.rebuild_rows();
        }
        if let Some(project_tree::Action::Focus(target)) = out.action {
            if let Some(execution) = self.projects.execution(&target) {
                self.focus_project_terminal(execution, outcome);
            }
        }
        out.handled || matches!(mouse.kind, MouseEventKind::Down(_))
    }
}
