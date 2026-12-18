//! Server-owned idle policy for kept Pi terminals. hc owns process lifecycle.
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use crate::{hc::state::RuntimeSnapshot, terminal::TerminalId};

use super::HeadlessServer;

#[derive(Default)]
pub(super) struct Hibernation {
    next_check: Option<Instant>,
    idle_since: HashMap<TerminalId, IdleCandidate>,
    next_wake_attempt: HashMap<TerminalId, Instant>,
}

struct IdleCandidate {
    since: Instant,
    pid: Option<u64>,
    turn: Option<u64>,
}

impl IdleCandidate {
    fn due(
        &mut self,
        now: Instant,
        pid: Option<u64>,
        turn: Option<u64>,
        timeout: Duration,
    ) -> bool {
        if (self.pid, self.turn) != (pid, turn) {
            *self = Self {
                since: now,
                pid,
                turn,
            };
        }
        if now.duration_since(self.since) < timeout {
            return false;
        }
        self.since = now;
        true
    }
}

fn eligible(s: &RuntimeSnapshot) -> bool {
    s.terminal
        .facts
        .get("keep")
        .and_then(|value| value.as_bool())
        == Some(true)
        && s.reported_status().is_some_and(|status| {
            status["app"] == "pi" && matches!(status["state"].as_str(), Some("idle" | "done"))
        })
}

impl HeadlessServer {
    pub(super) fn note_hibernation_focus(&mut self) {
        if self.hibernation.idle_since.is_empty() {
            return;
        }
        for (client, focus) in self.shell_focus_targets() {
            if self.clients[&client].outer_terminal_focus == Some(false) {
                continue;
            }
            if let Some(id) = focus.and_then(|focus| {
                self.app
                    .state
                    .workspaces
                    .get(focus.workspace_index)?
                    .terminal_id(focus.pane_id)
            }) {
                self.hibernation.idle_since.remove(id);
            }
        }
    }

    pub(super) fn tick_hibernation(&mut self, now: Instant) {
        if self.hibernation.next_check.is_some_and(|next| now < next) {
            return;
        }
        self.hibernation.next_check = Some(now + Duration::from_secs(1));
        let factory = &self.app.terminal_factory;
        if !factory.supports_hc_hibernation() {
            self.hibernation.idle_since.clear();
            self.hibernation.next_wake_attempt.clear();
            return;
        }
        let focused: HashSet<_> = self
            .clients
            .iter()
            .filter(|(_, client)| {
                client.is_active_shell_client() && client.outer_terminal_focus != Some(false)
            })
            .filter_map(|(&client, _)| self.shell_focus_target(client))
            .filter_map(|focus| {
                self.app
                    .state
                    .workspaces
                    .get(focus.workspace_index)?
                    .terminal_id(focus.pane_id)
            })
            .chain(self.terminal_attach_owners.keys().filter_map(|id| {
                self.app
                    .state
                    .terminals
                    .get_key_value(id.as_str())
                    .map(|(id, _)| id)
            }))
            .cloned()
            .collect();
        let terminals = &self.app.state.terminals;
        let reads: HashSet<_> = self
            .pending_alt_screen_reads
            .iter()
            .map(|read| &read.terminal_id)
            .collect();
        self.hibernation
            .next_wake_attempt
            .retain(|id, _| focused.contains(id));
        for id in &focused {
            let Some(terminal) = terminals
                .get(id)
                .filter(|terminal| terminal.hc_viewer_execution.is_none())
            else {
                continue;
            };
            let binding = match terminal.hc_snapshot.as_ref() {
                Some(snapshot) if snapshot.connected && snapshot.is_hibernated() => {
                    snapshot.binding.clone()
                }
                // A sleeping terminal has no PTY to attach to after a Herdr restart.
                // Probe the binding, then wake only if hc confirms it is sleeping.
                None => {
                    let Some(binding) = terminal
                        .hc_binding
                        .as_ref()
                        .and_then(|value| serde_json::from_value(value.clone()).ok())
                    else {
                        continue;
                    };
                    binding
                }
                Some(_) => {
                    self.hibernation.next_wake_attempt.remove(id);
                    continue;
                }
            };
            let next = self
                .hibernation
                .next_wake_attempt
                .entry(id.clone())
                .or_insert(now);
            if now >= *next {
                *next = now + Duration::from_secs(30);
                factory.set_hc_hibernation(&binding, None, terminal.hc_snapshot.is_none());
            }
        }

        let minutes = self.app.pi_hibernate_after_minutes;
        if minutes == 0 {
            self.hibernation.idle_since.clear();
            return;
        }
        let idle = |id: &TerminalId| {
            let terminal = terminals.get(id)?;
            let snapshot = terminal.hc_snapshot.as_ref()?;
            (!focused.contains(id)
                && !reads.contains(id)
                && terminal.hc_viewer_execution.is_none()
                && eligible(snapshot))
            .then_some(snapshot)
        };
        self.hibernation
            .idle_since
            .retain(|id, _| idle(id).is_some());
        let timeout = Duration::from_secs(u64::from(minutes) * 60);
        for id in terminals.keys() {
            let Some(snapshot) = idle(id) else { continue };
            let number = |key| {
                snapshot
                    .terminal
                    .facts
                    .get(key)
                    .and_then(|value| value.as_u64())
            };
            let (pid, turn) = (number("pid"), number("turn"));
            let candidate =
                self.hibernation
                    .idle_since
                    .entry(id.clone())
                    .or_insert(IdleCandidate {
                        since: now,
                        pid,
                        turn,
                    });
            if let (Some(pid), Some(turn)) = (pid, turn) {
                if candidate.due(now, Some(pid), Some(turn), timeout) {
                    factory.set_hc_hibernation(&snapshot.binding, Some((pid, turn)), false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_turn_or_process_restarts_the_idle_timeout() {
        let now = Instant::now();
        let timeout = Duration::from_secs(60);
        let mut clock = IdleCandidate {
            since: now,
            pid: Some(7),
            turn: Some(1),
        };
        assert!(!clock.due(now + timeout, Some(7), Some(2), timeout));
        assert!(!clock.due(now + 2 * timeout, Some(8), Some(2), timeout));
        assert!(clock.due(now + 3 * timeout, Some(8), Some(2), timeout));
        assert!(!clock.due(now + 3 * timeout, Some(8), Some(2), timeout));
    }

    #[test]
    fn only_connected_kept_idle_pi_is_eligible() {
        let mut snapshot = RuntimeSnapshot {
            binding: crate::hc::state::TerminalBinding {
                core_id: "core".into(),
                address: "t1".into(),
            },
            terminal: serde_json::from_value(serde_json::json!({
                "address": "t1", "keep": true, "reported": true,
                "status": {"app": "pi", "state": "idle"}
            }))
            .unwrap(),
            connected: true,
            attached: true,
            parked: false,
            error: None,
        };
        assert!(eligible(&snapshot));
        for (agent, state) in [("pi", "working"), ("pi", "blocked"), ("claude", "idle")] {
            snapshot.terminal.facts.insert(
                "status".into(),
                serde_json::json!({"app": agent, "state": state}),
            );
            assert!(!eligible(&snapshot));
        }
        snapshot.terminal.facts.insert(
            "status".into(),
            serde_json::json!({"app": "pi", "state": "done"}),
        );
        snapshot.connected = false;
        assert!(!eligible(&snapshot));
    }
}
