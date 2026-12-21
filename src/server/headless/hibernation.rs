//! Server-owned idle policy for kept Pi and Claude Code terminals. hc owns process lifecycle.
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
    /// Rate limit for idle-timer diagnostics: at most one line per terminal a minute.
    logged: HashMap<TerminalId, Instant>,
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

/// Minutes out of focus before this kept, idle terminal may hibernate, per
/// agent setting; `None` when its agent cannot or should not hibernate.
fn hibernate_after(s: &RuntimeSnapshot, pi_minutes: u32, claude_minutes: u32) -> Option<u32> {
    if s.terminal
        .facts
        .get("keep")
        .and_then(|value| value.as_bool())
        != Some(true)
        || !crate::hc::agent_session::runs_plain_shell(&s.terminal.facts)
    {
        return None;
    }
    let status = s.reported_status()?;
    if !matches!(status["state"].as_str(), Some("idle" | "done"))
        || !crate::hc::state::hibernating_app(&status["app"])
    {
        return None;
    }
    let minutes = match status["app"].as_str() {
        Some("pi") => pi_minutes,
        Some("claude-code") => claude_minutes,
        _ => 0,
    };
    (minutes > 0).then_some(minutes)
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

    /// hc confirmed these terminals awake: attach their lost viewers now,
    /// rather than on the next timed retry, so the woken agent shows at once.
    fn reattach_woken(&mut self) {
        let woken = self.app.terminal_factory.take_hc_woken();
        if woken.is_empty() {
            return;
        }
        let ids: Vec<TerminalId> = self
            .app
            .state
            .terminals
            .iter()
            .filter(|(_, terminal)| {
                !terminal
                    .hc_snapshot
                    .as_ref()
                    .is_some_and(|s| s.connected && s.attached)
                    && terminal
                        .hc_binding
                        .as_ref()
                        .and_then(|binding| binding.get("address"))
                        .and_then(|address| address.as_str())
                        .is_some_and(|address| woken.contains(address))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            tracing::info!(terminal = %id, "hc woke the terminal; reattaching now");
            self.app.hurry_hc_recovery(&id, Duration::ZERO);
        }
    }

    pub(super) fn tick_hibernation(&mut self, now: Instant) {
        self.reattach_woken();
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
        let mut waking = Vec::new();
        for id in &focused {
            let Some(terminal) = terminals
                .get(id)
                .filter(|terminal| terminal.hc_viewer_execution.is_none())
            else {
                continue;
            };
            let snapshot = terminal.hc_snapshot.as_ref();
            let binding = match snapshot {
                Some(snapshot) if snapshot.connected && snapshot.is_hibernated() => {
                    snapshot.binding.clone()
                }
                Some(snapshot) if snapshot.connected => {
                    self.hibernation.next_wake_attempt.remove(id);
                    continue;
                }
                // A sleeping terminal has no PTY to attach to after a Herdr restart,
                // and a viewer lost with its transport (the Mac slept) never hears
                // that hc still holds it asleep. Probe the binding, then wake only if
                // hc confirms it is sleeping.
                _ => {
                    let Some(binding) = terminal
                        .hc_binding
                        .as_ref()
                        .and_then(|value| serde_json::from_value(value.clone()).ok())
                    else {
                        continue;
                    };
                    binding
                }
            };
            let probe = !snapshot.is_some_and(|snapshot| snapshot.connected);
            if probe {
                waking.push(id.clone());
            }
            let next = self
                .hibernation
                .next_wake_attempt
                .entry(id.clone())
                .or_insert(now);
            if now >= *next {
                *next = now + Duration::from_secs(30);
                factory.set_hc_hibernation(&binding, None, probe);
            }
        }
        // The woken program reports within seconds; reattach right after it.
        for id in waking {
            self.app.hurry_hc_recovery(&id, Duration::from_secs(2));
        }
        let terminals = &self.app.state.terminals;
        let factory = &self.app.terminal_factory;

        let (pi_minutes, claude_minutes) = (
            self.app.pi_hibernate_after_minutes,
            self.app.claude_hibernate_after_minutes,
        );
        // A shared presentation may be one of several viewers of another machine's
        // core; only the core-owning server decides when its programs sleep.
        if factory.is_shared_source() || (pi_minutes == 0 && claude_minutes == 0) {
            self.hibernation.idle_since.clear();
            return;
        }
        let idle = |id: &TerminalId| {
            let terminal = terminals.get(id)?;
            let snapshot = terminal.hc_snapshot.as_ref()?;
            if focused.contains(id) || reads.contains(id) || terminal.hc_viewer_execution.is_some()
            {
                return None;
            }
            let minutes = hibernate_after(snapshot, pi_minutes, claude_minutes)?;
            Some((snapshot, minutes))
        };
        let logged = &mut self.hibernation.logged;
        let mut log = |id: &TerminalId, message: &str, minutes: Option<u32>| {
            if logged
                .get(id)
                .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(60))
            {
                return;
            }
            logged.insert(id.clone(), now);
            tracing::info!(terminal = %id, minutes, "{message}");
        };
        self.hibernation.idle_since.retain(|id, _| {
            let keep = idle(id).is_some();
            if !keep {
                log(id, "hibernation idle timer cleared", None);
            }
            keep
        });
        for id in terminals.keys() {
            let Some((snapshot, minutes)) = idle(id) else {
                continue;
            };
            let timeout = Duration::from_secs(u64::from(minutes) * 60);
            let number = |key| {
                snapshot
                    .terminal
                    .facts
                    .get(key)
                    .and_then(|value| value.as_u64())
            };
            let (pid, turn) = (number("pid"), number("turn"));
            if !self.hibernation.idle_since.contains_key(id) {
                log(id, "hibernation idle timer started", Some(minutes));
            }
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
                if factory.hc_hibernation_refused(&snapshot.binding.address, pid, turn) {
                    continue;
                }
                if candidate.due(now, Some(pid), Some(turn), timeout) {
                    tracing::info!(terminal = %id, address = %snapshot.binding.address, "hibernation requested");
                    factory.set_hc_hibernation(&snapshot.binding, Some((pid, turn)), false);
                }
            } else {
                log(
                    id,
                    "hibernation idle timer lacks pid or turn",
                    Some(minutes),
                );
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

    fn snapshot(status: serde_json::Value) -> RuntimeSnapshot {
        RuntimeSnapshot {
            binding: crate::hc::state::TerminalBinding {
                core_id: "core".into(),
                address: "t1".into(),
            },
            terminal: serde_json::from_value(serde_json::json!({
                "address": "t1", "keep": true, "reported": true, "status": status,
                "argv": ["/usr/bin/env", "-u", "TMUX", "--",
                    "/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\" -l"]
            }))
            .unwrap(),
            connected: true,
            attached: true,
            parked: false,
            error: None,
        }
    }

    #[test]
    fn only_plain_shell_panes_hibernate() {
        let with_argv = |argv: serde_json::Value| {
            let mut s = snapshot(serde_json::json!({"app": "pi", "state": "idle"}));
            s.terminal.facts.insert("argv".into(), argv);
            hibernate_after(&s, 30, 45)
        };
        for argv in [
            serde_json::json!(["/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\""]),
            serde_json::json!(["/bin/bash"]),
            serde_json::json!(["/usr/bin/env", "--", "/bin/zsh", "-l"]),
        ] {
            assert_eq!(with_argv(argv.clone()), Some(30), "{argv}");
        }
        // hc resumes only the agent's own command: a wrapper's environment or
        // sandbox would be lost, so those terminals stay awake.
        for argv in [
            serde_json::json!(["/bin/sh", "/home/u/psv-runs/r/gx10-run.sh"]),
            serde_json::json!([
                "unshare",
                "-Ur",
                "-m",
                "/bin/sh",
                "/home/u/psv-runs/r/run.sh"
            ]),
            serde_json::json!([
                "/bin/sh",
                "-c",
                "exec \"${SHELL:-/bin/sh}\" -c \"$1\"",
                "hc-command",
                "pi"
            ]),
            serde_json::json!(["pi"]),
            serde_json::json!(null),
        ] {
            assert_eq!(with_argv(argv.clone()), None, "{argv}");
        }
    }

    #[test]
    fn only_connected_kept_idle_pi_and_claude_are_eligible() {
        for (app, minutes) in [("pi", 30), ("claude-code", 45)] {
            for state in ["idle", "done"] {
                let mut s = snapshot(serde_json::json!({"app": app, "state": state}));
                assert_eq!(hibernate_after(&s, 30, 45), Some(minutes), "{app} {state}");
                s.connected = false;
                assert_eq!(hibernate_after(&s, 30, 45), None, "{app} disconnected");
            }
        }
        for (app, state) in [
            ("pi", "working"),
            ("pi", "blocked"),
            ("claude-code", "working"),
            ("claude-code", "blocked"),
            ("claude", "idle"),
            ("codex", "idle"),
        ] {
            let s = snapshot(serde_json::json!({"app": app, "state": state}));
            assert_eq!(hibernate_after(&s, 30, 45), None, "{app} {state}");
        }
        let mut parked = snapshot(serde_json::json!({"app": "pi", "state": "done"}));
        (parked.attached, parked.parked) = (false, true);
        assert_eq!(
            hibernate_after(&parked, 30, 45),
            None,
            "a parked viewer belongs to a shared presentation, which never sleeps panes"
        );
        let mut unkept = snapshot(serde_json::json!({"app": "claude-code", "state": "idle"}));
        unkept
            .terminal
            .facts
            .insert("keep".into(), serde_json::json!(false));
        assert_eq!(hibernate_after(&unkept, 30, 45), None);
    }

    #[test]
    fn each_agent_follows_its_own_setting() {
        let pi = snapshot(serde_json::json!({"app": "pi", "state": "idle"}));
        let claude = snapshot(serde_json::json!({"app": "claude-code", "state": "idle"}));
        assert_eq!(hibernate_after(&pi, 30, 0), Some(30));
        assert_eq!(hibernate_after(&claude, 30, 0), None);
        assert_eq!(hibernate_after(&pi, 0, 30), None);
        assert_eq!(hibernate_after(&claude, 0, 30), Some(30));
    }
}
