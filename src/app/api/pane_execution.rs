use super::responses::{encode_error, encode_success};
use crate::{
    api::schema::{PanePresentExecutionParams, ResponseResult, TerminalExecution},
    app::App,
    hc::state::TerminalBinding,
    layout::PaneId,
    terminal::TerminalRuntime,
};

impl App {
    fn pane_for_execution_binding(
        &self,
        binding: &TerminalBinding,
    ) -> Result<Option<(usize, PaneId)>, &'static str> {
        let mut found = None;
        for (ws_idx, workspace) in self.state.workspaces.iter().enumerate() {
            for (&pane_id, pane) in workspace.tabs.iter().flat_map(|tab| &tab.panes) {
                let raw = self
                    .state
                    .terminals
                    .get(&pane.attached_terminal_id)
                    .and_then(|terminal| terminal.hc_binding.as_ref());
                if raw.is_some_and(|raw| {
                    raw["core_id"].as_str() == Some(binding.core_id.as_str())
                        && raw["address"].as_str() == Some(binding.address.as_str())
                }) && found.replace((ws_idx, pane_id)).is_some()
                {
                    return Err("multiple direct panes have this hc binding");
                }
            }
        }
        Ok(found)
    }

    fn execution_pane_runtime(
        &self,
        ws_idx: usize,
        pane_id: PaneId,
        execution: &TerminalExecution,
        require_viewer: bool,
    ) -> Option<&TerminalRuntime> {
        let terminal_id = self.state.workspaces[ws_idx].terminal_id(pane_id)?;
        let terminal = self.state.terminals.get(terminal_id)?;
        let matches = match &terminal.hc_viewer_execution {
            Some(viewed) => viewed == execution,
            None => !require_viewer,
        };
        if matches {
            self.terminal_runtimes.get(terminal_id)
        } else {
            None
        }
    }

    pub(super) fn handle_pane_focus_execution(
        &mut self,
        id: String,
        execution: TerminalExecution,
    ) -> String {
        let binding = execution.binding();
        let (ws_idx, pane_id) = match self.pane_for_execution_binding(&binding) {
            Ok(Some(pane)) => pane,
            Ok(None) => {
                return encode_error(id, "pane_not_found", "no direct pane has this hc binding")
            }
            Err(error) => return encode_error(id, "ambiguous_execution", error),
        };
        let Some(runtime) = self.execution_pane_runtime(ws_idx, pane_id, &execution, false) else {
            return encode_error(
                id,
                "execution_unavailable",
                "the direct pane is no longer attached to this execution",
            );
        };
        if let Err(error) = self
            .terminal_factory
            .verify_execution(&binding, &execution, runtime)
        {
            return encode_error(id, "execution_unavailable", error.to_string());
        }
        self.focus_api_pane(id, ws_idx, pane_id)
    }

    pub(super) fn handle_pane_present_execution(
        &mut self,
        id: String,
        params: PanePresentExecutionParams,
    ) -> String {
        let Some(ws_idx) = self.parse_workspace_id(&params.workspace_id) else {
            return encode_error(id, "workspace_not_found", "workspace not found");
        };
        let execution = params.execution;
        let binding = execution.binding();
        let existing = match self.pane_for_execution_binding(&binding) {
            Ok(existing) => existing,
            Err(error) => return encode_error(id, "ambiguous_execution", error),
        };
        let pane_id = if let Some((existing_ws, pane_id)) = existing {
            if existing_ws != ws_idx {
                return encode_error(
                    id,
                    "execution_conflict",
                    "execution already has a pane in another workspace",
                );
            }
            let Some(runtime) = self.execution_pane_runtime(ws_idx, pane_id, &execution, true)
            else {
                return encode_error(
                    id,
                    "execution_conflict",
                    "existing pane is not an attached viewer of this execution",
                );
            };
            if let Err(error) = self
                .terminal_factory
                .verify_execution(&binding, &execution, runtime)
            {
                return encode_error(id, "execution_unavailable", error.to_string());
            }
            pane_id
        } else {
            let (rows, cols) = self.state.new_pane_size(crate::ui::NewPanePlacement::Alone);
            let appearance = self.pane_host_terminal_appearance();
            let workspace = &mut self.state.workspaces[ws_idx];
            let (tab_idx, terminal, runtime) = match workspace.create_tab_attached(
                rows,
                cols,
                workspace.identity_cwd.clone(),
                self.state.pane_scrollback_limit_bytes,
                self.state.host_terminal_theme,
                appearance,
                &binding,
                &self.terminal_factory,
                Some(&execution),
            ) {
                Ok(attached) => attached,
                Err(error) => return encode_error(id, "execution_unavailable", error.to_string()),
            };
            let pane_id = workspace.tabs[tab_idx].root_pane;
            self.terminal_runtimes.insert(terminal.id.clone(), runtime);
            self.state.terminals.insert(terminal.id.clone(), terminal);
            self.state.remove_alias_shadowed_by_new_pane(pane_id);
            self.schedule_session_save();
            self.emit_tab_created_events(ws_idx, tab_idx);
            pane_id
        };
        match self.pane_info(ws_idx, pane_id) {
            Some(pane) => encode_success(id, ResponseResult::PaneInfo { pane }),
            None => encode_error(id, "pane_not_found", "direct pane not found"),
        }
    }
}
