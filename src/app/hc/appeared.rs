//! Programs another viewer (or a shell) starts on this viewer's core after it
//! opened: each becomes a tab here, attached only, never launched.
use super::*;
use crate::hc::state::{Terminal, TerminalBinding};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// A program to add: its binding, its folder, and the terminal it was
/// started from, when the core says.
pub(super) struct Appeared {
    pub(super) binding: TerminalBinding,
    pub(super) cwd: PathBuf,
    pub(super) parent: Option<String>,
}

/// The live programs among `terminals` this viewer should add: owner-local,
/// not hosting the launching client, and not already shown by any pane.
pub(super) fn programs_to_add(
    core: &str,
    terminals: Vec<Terminal>,
    shown: &HashSet<(String, String)>,
    excluded_pids: &HashSet<u32>,
) -> Vec<Appeared> {
    terminals
        .into_iter()
        .filter(|terminal| !crate::hc_entry::is_hidden(&terminal.facts))
        .filter(|terminal| {
            terminal
                .facts
                .get("state")
                .and_then(serde_json::Value::as_str)
                == Some("live")
        })
        .filter(|terminal| {
            !terminal
                .facts
                .get("pid")
                .and_then(serde_json::Value::as_u64)
                .and_then(|pid| u32::try_from(pid).ok())
                .is_some_and(|pid| excluded_pids.contains(&pid))
        })
        .filter_map(|terminal| {
            let binding = TerminalBinding {
                core_id: core.to_owned(),
                address: terminal.address,
            };
            (!binding.address.contains('/')
                && binding.validate().is_ok()
                && !shown.contains(&(binding.core_id.clone(), binding.address.clone())))
            .then(|| {
                let fact = |key: &str| {
                    terminal
                        .facts
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .filter(|value| !value.is_empty())
                };
                Appeared {
                    cwd: PathBuf::from(fact("cwd").unwrap_or_default()),
                    parent: fact("parent").map(str::to_owned),
                    binding,
                }
            })
        })
        .collect()
}

fn has_shared_placement(terminal: &Terminal) -> bool {
    [crate::hc_entry::SPACE_LABEL, crate::hc_entry::TAB_LABEL]
        .iter()
        .all(|label| {
            terminal
                .facts
                .get("labels")
                .and_then(|labels| labels.get(label))
                .and_then(serde_json::Value::as_str)
                .is_some_and(|id| !id.trim().is_empty())
        })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Placement {
    Join(usize),
    /// A workspace of its own, opened in its folder.
    New,
}

/// Where a new program goes: beside the terminal it was started from, else
/// in the workspace opened in its folder, else in a workspace of its own.
/// Only a program with no folder falls back to the active workspace: one
/// unrelated to it (a run started with `--no-parent`) must not take it in.
pub(super) fn workspace_for(
    parent: Option<usize>,
    identities: impl Iterator<Item = PathBuf>,
    cwd: &Path,
    active: Option<usize>,
) -> Option<Placement> {
    if let Some(index) = parent {
        return Some(Placement::Join(index));
    }
    if cwd.as_os_str().is_empty() {
        return active.map(Placement::Join);
    }
    Some(
        identities
            .enumerate()
            .find(|(_, identity)| identity == cwd)
            .map_or(Placement::New, |(index, _)| Placement::Join(index)),
    )
}

impl App {
    pub(crate) fn add_appeared_hc_programs(
        &mut self,
        generation: u64,
        core: String,
        mut terminals: Vec<Terminal>,
        deferred: bool,
    ) {
        // With a shared layout, the viewer that started it places it there;
        // only a program still unplaced after a while (a shell's) is added.
        let shares_layout = self.terminal_factory.shares_herdr_app_layout();
        if !deferred && shares_layout {
            self.terminal_factory.send_later(
                AppEvent::HcProgramsAppeared {
                    generation,
                    core_id: core,
                    terminals,
                    deferred: true,
                },
                std::time::Duration::from_secs(2),
                self.event_tx.clone(),
            );
            return;
        }
        let Some(source) = self.terminal_factory.source_state() else {
            return;
        };
        if source.generation != generation
            || source
                .client
                .as_ref()
                .is_none_or(|client| client.hello.core.id != core)
        {
            return;
        }
        // Before the first view exists, first-open discovery shows them.
        if self.state.workspaces.is_empty() || self.hc_recovery.initial_inventory_due.is_some() {
            return;
        }
        let shown: HashSet<(String, String)> = self
            .state
            .terminals
            .values()
            .filter_map(|terminal| {
                let binding = terminal.hc_binding.as_ref()?;
                Some((
                    binding["core_id"].as_str()?.to_owned(),
                    binding["address"].as_str()?.to_owned(),
                ))
            })
            .collect();
        // The document places these programs. Adding a provisional tab can
        // publish the wrong layout if the creating viewer's write is delayed.
        if shares_layout {
            let before = terminals.len();
            terminals.retain(|terminal| !has_shared_placement(terminal));
            if before != terminals.len() {
                self.request_layout_sync();
            }
        }
        let programs = programs_to_add(
            &core,
            terminals,
            &shown,
            &crate::hc_entry::excluded_program_pids(),
        );
        for Appeared {
            binding,
            cwd,
            parent,
        } in programs
        {
            let parent = parent.and_then(|address| self.workspace_showing(&core, &address));
            let placement = workspace_for(
                parent,
                self.state
                    .workspaces
                    .iter()
                    .map(|workspace| workspace.identity_cwd.clone()),
                &cwd,
                self.state.active,
            );
            let ws_idx = match placement {
                Some(Placement::Join(index)) => index,
                Some(Placement::New) => {
                    self.open_workspace_for_appeared(&binding, cwd);
                    continue;
                }
                None => return,
            };
            let (rows, cols) = self.state.new_pane_size(crate::ui::NewPanePlacement::Alone);
            let scrollback = self.state.pane_scrollback_limit_bytes;
            let theme = self.state.host_terminal_theme;
            let appearance = self.pane_host_terminal_appearance();
            let Some(workspace) = self.state.workspaces.get_mut(ws_idx) else {
                return;
            };
            match workspace.create_tab_attached(
                rows,
                cols,
                cwd,
                scrollback,
                theme,
                appearance,
                &binding,
                &self.terminal_factory,
                None,
            ) {
                Ok((tab_idx, terminal, runtime)) => {
                    self.terminal_runtimes.insert(terminal.id.clone(), runtime);
                    self.state.terminals.insert(terminal.id.clone(), terminal);
                    self.state.remove_alias_shadowed_by_new_pane(
                        self.state.workspaces[ws_idx].tabs[tab_idx].root_pane,
                    );
                    self.schedule_session_save();
                    self.emit_tab_created_events(ws_idx, tab_idx);
                    tracing::info!(address = %binding.address, "showing a program another viewer started");
                }
                Err(error) => {
                    tracing::warn!(%error, address = %binding.address, "a new program on the core could not be shown");
                }
            }
        }
        self.render_dirty.request_generic();
        self.render_notify.notify_one();
    }

    /// The workspace with a pane on `address` of `core`, if this view shows it.
    fn workspace_showing(&self, core: &str, address: &str) -> Option<usize> {
        let terminal_id = self.state.terminals.iter().find_map(|(id, terminal)| {
            let binding = terminal.hc_binding.as_ref()?;
            (binding["core_id"].as_str() == Some(core)
                && binding["address"].as_str() == Some(address))
            .then_some(id)
        })?;
        self.state.workspaces.iter().position(|workspace| {
            workspace.tabs.iter().any(|tab| {
                tab.panes
                    .values()
                    .any(|pane| &pane.attached_terminal_id == terminal_id)
            })
        })
    }

    /// Show `binding` in a new workspace opened in its folder, without
    /// taking focus from the one in use.
    fn open_workspace_for_appeared(&mut self, binding: &TerminalBinding, cwd: PathBuf) {
        let (rows, cols) = self.state.new_pane_size(crate::ui::NewPanePlacement::Alone);
        match crate::workspace::Workspace::new_attached(
            cwd,
            rows,
            cols,
            self.state.pane_scrollback_limit_bytes,
            self.state.host_terminal_theme,
            self.pane_host_terminal_appearance(),
            self.event_tx.clone(),
            self.render_notify.clone(),
            self.render_dirty.clone(),
            binding,
            &self.terminal_factory,
        ) {
            Ok((workspace, terminal, runtime)) => {
                self.terminal_runtimes.insert(terminal.id.clone(), runtime);
                self.state.terminals.insert(terminal.id.clone(), terminal);
                self.state.workspaces.push(workspace);
                let ws_idx = self.state.workspaces.len() - 1;
                self.state.remove_alias_shadowed_by_new_pane(
                    self.state.workspaces[ws_idx].tabs[0].root_pane,
                );
                if self.state.active.is_none() {
                    self.state.active = Some(ws_idx);
                }
                crate::logging::workspace_created(
                    &self.state.workspaces[ws_idx].id,
                    self.state.workspaces[ws_idx].tabs[0].root_pane.raw(),
                );
                self.schedule_session_save();
                self.emit_workspace_open_events(ws_idx);
                tracing::info!(address = %binding.address, "showing a program another viewer started in a workspace of its own");
            }
            Err(error) => {
                tracing::warn!(%error, address = %binding.address, "a new program on the core could not be shown");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal(address: &str, state: &str, pid: u64, cwd: &str) -> Terminal {
        serde_json::from_value(serde_json::json!({
            "address": address, "state": state, "pid": pid, "cwd": cwd
        }))
        .unwrap()
    }

    #[test]
    fn only_new_live_local_programs_are_added() {
        let shown = HashSet::from([("core".to_owned(), "t1".to_owned())]);
        let added = programs_to_add(
            "core",
            vec![
                terminal("t1", "live", 10, "/a"),
                terminal("t2", "live", 20, "/b"),
                terminal("t3", "finished", 30, "/c"),
                terminal("gx10/t4", "live", 40, "/d"),
                terminal("t5", "live", 50, "/e"),
                terminal("t06", "live", 60, "/f"),
                serde_json::from_value(serde_json::json!({
                    "address": "t7", "state": "live", "pid": 70, "cwd": "/g",
                    "labels": {"herdr-native.hidden": "1"}
                }))
                .unwrap(),
            ],
            &shown,
            &HashSet::from([50]),
        );
        let addresses: Vec<_> = added
            .iter()
            .map(|program| (program.binding.address.as_str(), program.cwd.clone()))
            .collect();
        assert_eq!(addresses, [("t2", PathBuf::from("/b"))]);
        assert_eq!(added[0].binding.core_id, "core");
        assert_eq!(added[0].parent, None);
        // The terminal it was started from comes along when the core says.
        let added = programs_to_add(
            "core",
            vec![serde_json::from_value(serde_json::json!({
                "address": "t8", "state": "live", "pid": 80, "cwd": "/h", "parent": "t2"
            }))
            .unwrap()],
            &shown,
            &HashSet::new(),
        );
        assert_eq!(added[0].parent.as_deref(), Some("t2"));
    }

    #[test]
    fn only_complete_placement_labels_defer_to_the_shared_layout() {
        for (labels, expected) in [
            (
                serde_json::json!({"herdr.space":"sp1", "herdr.tab":"tb1"}),
                true,
            ),
            (serde_json::json!({"herdr.space":"sp1"}), false),
            (
                serde_json::json!({"herdr.space":"sp1", "herdr.tab":""}),
                false,
            ),
            (serde_json::json!({}), false),
        ] {
            let terminal = serde_json::from_value(serde_json::json!({
                "address": "t1", "state": "live", "labels": labels,
            }))
            .unwrap();
            assert_eq!(has_shared_placement(&terminal), expected);
        }
    }

    #[test]
    fn a_new_program_joins_its_parent_or_its_folder_else_opens_its_own_workspace() {
        let identities = || [PathBuf::from("/a"), PathBuf::from("/b")].into_iter();
        // Beside the terminal it was started from, wherever its folder is.
        assert_eq!(
            workspace_for(Some(0), identities(), Path::new("/b"), Some(1)),
            Some(Placement::Join(0))
        );
        assert_eq!(
            workspace_for(None, identities(), Path::new("/b"), Some(0)),
            Some(Placement::Join(1))
        );
        // Unrelated to every workspace, the active one included: its own.
        assert_eq!(
            workspace_for(None, identities(), Path::new("/a/sub"), Some(0)),
            Some(Placement::New)
        );
        assert_eq!(
            workspace_for(None, identities(), Path::new("/z"), None),
            Some(Placement::New)
        );
        // With no folder to go by, the active workspace still takes it.
        assert_eq!(
            workspace_for(None, identities(), Path::new(""), Some(1)),
            Some(Placement::Join(1))
        );
        assert_eq!(workspace_for(None, identities(), Path::new(""), None), None);
    }
}
