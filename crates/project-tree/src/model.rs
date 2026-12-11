//! Pure classification of hc terminal records. No IO.

use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// One hc terminal: the address as the reading core lists it (`t1nr` or
/// `machine/t1nr`) and every fact hc reported, kept losslessly.
#[derive(Debug, Clone, PartialEq)]
pub struct Terminal {
    pub address: String,
    pub facts: Map<String, Value>,
}

/// What a click points at: a terminal on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TerminalRef {
    /// Machine name; the reading core's own terminals get the `here` name.
    pub machine: String,
    /// The machine-local hc address, e.g. `t1nr`.
    pub address: String,
    /// The address as the reading core routes it (`t490s-wsl/t1nr`).
    pub route: String,
}

/// hc's canonical execution identity (`terminal.identity`), when the
/// terminal's core reports one. Hosts focus a terminal by it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Execution {
    pub owner_core_id: String,
    pub terminal_address: String,
    pub holder_instance: String,
    pub program_instance: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Working,
    Blocked,
    Idle,
    Done,
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub target: TerminalRef,
    /// The agent hc detected, else the foreground program's name.
    pub program: String,
    pub agent: bool,
    pub status: Status,
    pub status_text: String,
    pub cwd: String,
    pub title: String,
    /// The Herdr workspace (`where` label before ` / `), if any.
    pub space: Option<String>,
    /// From the `execution` fact, when the host supplied one.
    pub execution: Option<Execution>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Worker {
    pub entry: Entry,
    pub task: String,
    pub attempt: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// sha256(supervisor cwd)[:8], the key pi-supervisor puts in `psv.project`.
    pub key: String,
    pub name: String,
    pub supervisor: Option<Entry>,
    pub workers: Vec<Worker>,
    /// Other terminals in the run's work dir: repo shells, `hc attach` viewers.
    pub extras: Vec<Entry>,
}

impl Run {
    pub fn live(&self) -> bool {
        !self.workers.is_empty()
            || self
                .supervisor
                .as_ref()
                .is_some_and(|s| matches!(s.status, Status::Working | Status::Blocked))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    pub name: String,
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MachineGroup {
    pub machine: String,
    pub terminals: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Model {
    pub projects: Vec<Project>,
    /// Every other visible terminal, by machine.
    pub others: Vec<MachineGroup>,
}

impl Model {
    pub fn find(&self, target: &TerminalRef) -> Option<&Entry> {
        let runs = self.projects.iter().flat_map(|p| &p.runs);
        runs.flat_map(|r| {
            r.supervisor
                .iter()
                .chain(r.workers.iter().map(|w| &w.entry))
                .chain(&r.extras)
        })
        .chain(self.others.iter().flat_map(|m| &m.terminals))
        .find(|e| &e.target == target)
    }
}

const SHELLS: &[&str] = &["sh", "bash", "zsh", "fish", "env", "dash"];

fn psv_project() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?P<name>.+)-(?P<key>[0-9a-f]{8})-[0-9a-f]{4}$").expect("static regex")
    })
}

fn work_dir() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/\.pi-supervisor/work/[^/]*-(?P<key>[0-9a-f]{8})-[0-9a-f]{4}(?:/|$)")
            .expect("static regex")
    })
}

fn attempt() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-a(?P<n>\d+)/?$").expect("static regex"))
}

fn base(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

fn parent(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit_once('/')
        .map_or("", |(p, _)| p)
}

pub(crate) fn run_key(cwd: &str) -> String {
    let digest = Sha256::digest(cwd.as_bytes());
    digest[..4].iter().map(|b| format!("{b:02x}")).collect()
}

fn str_of<'a>(facts: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    facts.get(key).and_then(Value::as_str)
}

fn argv(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Supervisor and the project it belongs to: `<project>/runs/<run>` or `<project>/<run>`.
fn project_of(cwd: &str) -> String {
    let up = parent(cwd);
    let name = if base(up) == "runs" {
        base(parent(up))
    } else {
        base(up)
    };
    if name.is_empty() {
        "?".into()
    } else {
        name.into()
    }
}

struct Parsed<'a> {
    entry: Entry,
    argv: Vec<&'a str>,
    labels: Option<&'a Map<String, Value>>,
}

fn parse<'a>(terminal: &'a Terminal, here: &str) -> Parsed<'a> {
    let facts = &terminal.facts;
    let (machine, address) = match terminal.address.rsplit_once('/') {
        Some((m, a)) => (m.to_string(), a.to_string()),
        None => (here.to_string(), terminal.address.clone()),
    };
    let foreground = facts.get("foreground").and_then(Value::as_object);
    let fg_argv = argv(foreground.and_then(|f| f.get("argv")));
    let argv = if fg_argv.is_empty() {
        self::argv(facts.get("argv"))
    } else {
        fg_argv
    };
    let cwd = foreground
        .and_then(|f| str_of(f, "cwd"))
        .or_else(|| str_of(facts, "cwd"))
        .unwrap_or_default()
        .to_string();
    let labels = facts.get("labels").and_then(Value::as_object);
    let (status_text, app) = match facts.get("status") {
        Some(Value::Object(s)) => (
            str_of(s, "state").unwrap_or("").to_string(),
            str_of(s, "app"),
        ),
        Some(Value::String(s)) => (s.clone(), None),
        _ => (String::new(), None),
    };
    let status = match status_text.as_str() {
        "working" => Status::Working,
        "blocked" => Status::Blocked,
        "idle" => Status::Idle,
        "done" => Status::Done,
        _ => Status::None,
    };
    let detected = str_of(facts, "agent").or(app).filter(|a| !a.is_empty());
    let program = detected
        .map(str::to_string)
        .or_else(|| argv.first().map(|a| base(a).to_string()))
        .unwrap_or_else(|| "?".into());
    // hc reports plain shells as `agent: "sh"` too.
    let agent = !SHELLS.contains(&program.as_str());
    let space = labels
        .and_then(|l| str_of(l, "where"))
        .or_else(|| str_of(facts, "where"))
        .map(|w| w.split(" / ").next().unwrap_or(w).to_string())
        .filter(|w| !w.is_empty());
    let title = str_of(facts, "title").unwrap_or_default().to_string();
    let execution = facts
        .get("execution")
        .and_then(Value::as_object)
        .and_then(|e| {
            let field = |k: &str| str_of(e, k).filter(|v| !v.is_empty()).map(str::to_string);
            Some(Execution {
                owner_core_id: field("owner_core_id")?,
                terminal_address: field("terminal_address")?,
                holder_instance: field("holder_instance")?,
                program_instance: field("program_instance")?,
            })
        });
    Parsed {
        entry: Entry {
            target: TerminalRef {
                machine,
                address,
                route: terminal.address.clone(),
            },
            program,
            agent,
            status,
            status_text,
            cwd,
            title,
            space,
            execution,
        },
        argv,
        labels,
    }
}

/// Group hc terminals into Projects → Supervisor Runs → Workers, and the rest
/// by machine. `here` names the reading core's own machine.
pub fn classify(terminals: &[Terminal], here: &str) -> Model {
    let mut runs: BTreeMap<String, (String, Run)> = BTreeMap::new();
    let mut others: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let blank = |key: &str, name: &str| Run {
        key: key.into(),
        name: name.into(),
        supervisor: None,
        workers: Vec::new(),
        extras: Vec::new(),
    };
    for terminal in terminals {
        let Parsed {
            entry,
            argv,
            labels,
        } = parse(terminal, here);
        let label = |k: &str| labels.and_then(|l| str_of(l, k));
        let supervisor = argv.iter().take(2).any(|a| base(a) == "pi-supervisor");
        if supervisor {
            let key = run_key(&entry.cwd);
            let (project, run) = runs
                .entry(key.clone())
                .or_insert_with(|| (String::new(), blank(&key, base(&entry.cwd))));
            *project = project_of(&entry.cwd);
            run.name = base(&entry.cwd).to_string();
            // A rerun in the same dir: keep the live supervisor, show the other as extra.
            match run.supervisor.take() {
                Some(old) if !matches!(entry.status, Status::Working | Status::Blocked) => {
                    run.extras.push(entry);
                    run.supervisor = Some(old);
                }
                Some(old) => {
                    run.extras.push(old);
                    run.supervisor = Some(entry);
                }
                None => run.supervisor = Some(entry),
            }
        } else if let (Some(found), Some(task)) = (
            label("psv.project").and_then(|p| psv_project().captures(p)),
            label("psv.task").filter(|t| !t.is_empty()),
        ) {
            let key = found["key"].to_string();
            let attempt = attempt()
                .captures(&entry.cwd)
                .and_then(|c| c["n"].parse().ok());
            let (_, run) = runs
                .entry(key.clone())
                .or_insert_with(|| (String::new(), blank(&key, &found["name"])));
            run.workers.push(Worker {
                entry,
                task: task.to_string(),
                attempt,
            });
        } else if let Some(found) = work_dir().captures(&entry.cwd) {
            let key = found["key"].to_string();
            let (_, run) = runs
                .entry(key.clone())
                .or_insert_with(|| (String::new(), blank(&key, "?")));
            run.extras.push(entry);
        } else if label("herdr-native.hidden") != Some("1") {
            others
                .entry(entry.target.machine.clone())
                .or_default()
                .push(entry);
        }
    }
    let mut projects: BTreeMap<String, Vec<Run>> = BTreeMap::new();
    for (_, (project, mut run)) in runs {
        // Shells/viewers alone are not a run.
        if run.supervisor.is_none() && run.workers.is_empty() {
            continue;
        }
        run.workers.sort_by(|a, b| {
            (&a.task, a.attempt, &a.entry.target.route).cmp(&(
                &b.task,
                b.attempt,
                &b.entry.target.route,
            ))
        });
        run.extras
            .sort_by(|a, b| a.target.route.cmp(&b.target.route));
        let project = if project.is_empty() {
            "(no supervisor)".to_string()
        } else {
            project
        };
        projects.entry(project).or_default().push(run);
    }
    Model {
        projects: projects
            .into_iter()
            .map(|(name, mut runs)| {
                runs.sort_by(|a, b| a.name.cmp(&b.name));
                Project { name, runs }
            })
            .collect(),
        others: others
            .into_iter()
            .map(|(machine, mut terminals)| {
                terminals.sort_by(|a, b| {
                    (a.space.is_none(), &a.space, !a.agent, &a.target.address).cmp(&(
                        b.space.is_none(),
                        &b.space,
                        !b.agent,
                        &b.target.address,
                    ))
                });
                MachineGroup { machine, terminals }
            })
            .collect(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn terminal(address: &str, facts: Value) -> Terminal {
        Terminal {
            address: address.into(),
            facts: facts.as_object().cloned().unwrap_or_default(),
        }
    }

    const SUP_CWD: &str = "/Users/leon/mle-bench-eval/runs/spooky-author-identification";

    pub(crate) fn fleet() -> Vec<Terminal> {
        let slug = format!("spooky-author-identifica-{}-a5d6", run_key(SUP_CWD));
        let wt = format!("/home/u/.pi-supervisor/work/{slug}/wt/a5d6-stacked-style-a1");
        vec![
            terminal(
                "mac-m1/t1j1",
                json!({
                "foreground": {"argv": ["node", "/Users/leon/.local/bin/pi-supervisor"], "cwd": SUP_CWD},
                "status": {"app": "pi", "state": "working"},
                "labels": {"herdr-native.hidden": "1"}}),
            ),
            terminal(
                "t490s-wsl/t1nr",
                json!({
                "foreground": {"argv": ["pi-bolt", "--approve"], "cwd": wt},
                "status": {"app": "pi", "state": "working"},
                "labels": {"herdr-native.hidden": "1", "psv.project": slug, "psv.task": "stacked-style"}}),
            ),
            // An `hc attach` viewer in the same worktree: not a Worker.
            terminal(
                "t490s-wsl/t1nt",
                json!({
                "foreground": {"argv": ["hc", "attach"], "cwd": wt},
                "status": {"app": "pi", "state": "working"}, "agent": "pi"}),
            ),
            terminal(
                "mac-m1/t1gy",
                json!({
                "foreground": {"argv": ["node", "/Users/leon/.local/bin/pi-supervisor"],
                               "cwd": "/Users/leon/shop-bench-eval/runs/shop-10"},
                "status": {"app": "pi", "state": "done"}}),
            ),
            terminal(
                "t2jw",
                json!({"agent": "claude-code", "status": "idle", "cwd": "/home/l/coa",
                                     "labels": {"where": "COA / 1"}}),
            ),
            terminal(
                "t3r8",
                json!({"agent": "sh", "argv": ["/bin/sh"], "cwd": "/home/l"}),
            ),
            terminal(
                "mac-m1/t1hh",
                json!({"argv": ["/bin/sh"], "labels": {"herdr-native.hidden": "1"}}),
            ),
        ]
    }

    #[test]
    fn a_worker_joins_its_supervisor_through_the_cwd_hash_despite_a_truncated_name() {
        let model = classify(&fleet(), "leon");
        let mle = model
            .projects
            .iter()
            .find(|p| p.name == "mle-bench-eval")
            .expect("project");
        assert_eq!(mle.runs.len(), 1);
        let run = &mle.runs[0];
        assert_eq!(run.name, "spooky-author-identification");
        assert_eq!(
            run.supervisor.as_ref().map(|s| s.target.route.as_str()),
            Some("mac-m1/t1j1")
        );
        assert_eq!(run.workers.len(), 1);
        assert_eq!(run.workers[0].entry.target.route, "t490s-wsl/t1nr");
        assert_eq!(run.workers[0].task, "stacked-style");
        assert_eq!(run.workers[0].attempt, Some(1));
        assert!(run.live());
    }

    #[test]
    fn a_viewer_in_the_worktree_is_an_extra_not_a_worker_or_unassigned() {
        let model = classify(&fleet(), "leon");
        let run = &model
            .projects
            .iter()
            .find(|p| p.name == "mle-bench-eval")
            .expect("project")
            .runs[0];
        assert_eq!(
            run.extras
                .iter()
                .map(|e| e.target.route.as_str())
                .collect::<Vec<_>>(),
            ["t490s-wsl/t1nt"]
        );
        assert!(model.others.iter().all(|m| m.machine != "t490s-wsl"));
    }

    #[test]
    fn hidden_terminals_stay_out_of_unassigned_and_local_ones_take_the_here_name() {
        let model = classify(&fleet(), "leon");
        let names: Vec<_> = model.others.iter().map(|m| m.machine.as_str()).collect();
        assert_eq!(names, ["leon"]);
        let leon = &model.others[0].terminals;
        assert_eq!(
            leon.iter()
                .map(|e| e.target.address.as_str())
                .collect::<Vec<_>>(),
            ["t2jw", "t3r8"]
        );
        assert_eq!(leon[0].space.as_deref(), Some("COA"));
        assert!(leon[0].agent && !leon[1].agent);
        assert!(leon[0].execution.is_none());
    }

    #[test]
    fn an_execution_fact_is_read_only_when_complete() {
        let full = json!({"owner_core_id": "c", "terminal_address": "t1", "holder_instance": "h", "program_instance": "p"});
        let mut partial = full.clone();
        partial["program_instance"] = json!("");
        let model = classify(
            &[
                terminal("t1", json!({"agent": "pi", "execution": full})),
                terminal("t2", json!({"agent": "pi", "execution": partial})),
            ],
            "here",
        );
        let ts = &model.others[0].terminals;
        assert_eq!(
            ts[0].execution.as_ref().map(|e| e.owner_core_id.as_str()),
            Some("c")
        );
        assert!(ts[1].execution.is_none());
    }

    #[test]
    fn a_finished_supervisor_without_workers_is_not_live() {
        let model = classify(&fleet(), "leon");
        let shop = model
            .projects
            .iter()
            .find(|p| p.name == "shop-bench-eval")
            .expect("project");
        assert!(!shop.runs[0].live());
    }

    #[test]
    fn workers_without_a_supervisor_terminal_still_form_a_run() {
        let terminals: Vec<_> = fleet()
            .into_iter()
            .filter(|t| t.address != "mac-m1/t1j1")
            .collect();
        let model = classify(&terminals, "leon");
        let orphan = model
            .projects
            .iter()
            .find(|p| p.name == "(no supervisor)")
            .expect("orphan project");
        assert_eq!(orphan.runs[0].name, "spooky-author-identifica");
        assert!(orphan.runs[0].supervisor.is_none());
    }
}
