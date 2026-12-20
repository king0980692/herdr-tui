//! A remote presentation session only holds hc viewers for terminals its clients show.
use std::collections::HashSet;

use super::*;

impl HeadlessServer {
    pub(super) fn sync_shared_hc_viewers(&mut self) {
        if !self.app.terminal_factory.is_shared_source() {
            return;
        }
        let mut visible = HashSet::new();
        let mut active_client = false;
        for (&client_id, client) in &self.clients {
            if !client.is_active_shell_client() {
                continue;
            }
            active_client = true;
            let Some(target) = self.shell_target_for_client(client_id) else {
                continue;
            };
            let Some(workspace) = self.app.state.workspaces.get(target.workspace_index) else {
                continue;
            };
            let Some(tab) = workspace.tabs.get(target.tab_index) else {
                continue;
            };
            for pane in tab.panes.values() {
                visible.insert(pane.attached_terminal_id.clone());
            }
        }
        if active_client {
            if let Some(session) = self.app.state.session_terminal.as_ref() {
                visible.insert(session.terminal_id.clone());
            }
            if let Some(popup) = self.app.state.popup_pane.as_ref() {
                visible.insert(popup.terminal_id.clone());
            }
        }
        let ids: Vec<_> = self.app.state.terminals.keys().cloned().collect();
        let mut dead = Vec::new();
        for id in ids {
            let Some(runtime) = self.app.terminal_runtimes.get(&id) else {
                continue;
            };
            let Some(snapshot) = runtime.hc_snapshot() else {
                continue;
            };
            if visible.contains(&id) {
                if !snapshot.connected {
                    dead.push(id);
                    continue;
                }
                let sleeping = matches!(
                    snapshot
                        .terminal
                        .facts
                        .get("reason")
                        .and_then(serde_json::Value::as_str),
                    Some("hibernating" | "hibernated" | "waking")
                );
                if !sleeping {
                    runtime.unpark_hc_viewer();
                }
            } else {
                runtime.park_hc_viewer();
            }
        }
        for id in dead {
            self.app.recover_dead_hc_viewer(&id);
        }
    }
}
