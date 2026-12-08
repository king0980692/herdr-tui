//! Client-owned polling of an explicitly registered, read-only Supervisor source.

use super::ClientLoopEvent;
use serde::Deserialize;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt as _;

const MAX_REGISTRATION: usize = 16 * 1024;
const MAX_SNAPSHOT: usize = 1024 * 1024;
const MAX_PROJECTS: usize = 64;
const POLL_INTERVAL: Duration = Duration::from_secs(15);
const LIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);
const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    target: String,
    executable: String,
    config: String,
    authority_id: String,
    epoch: String,
    project_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot {
    schema_version: u32,
    authority_id: String,
    epoch: String,
    source_revision: String,
    pub(super) source_updated_at: String,
    pub(super) projects: Vec<Project>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Project {
    pub(super) project_id: String,
    pub(super) name: String,
    pub(super) state: String,
    pub(super) supervisor: Supervisor,
    pub(super) tasks: Vec<Task>,
    pub(super) workers: Vec<Worker>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Supervisor {
    pub(super) supervisor_id: String,
    pub(super) name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Task {
    pub(super) task_id: String,
    pub(super) name: String,
    pub(super) state: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Worker {
    pub(super) task_id: String,
    pub(super) attempt_number: u64,
    pub(super) machine: Option<String>,
    pub(super) state: String,
    pub(super) execution: Option<crate::api::schema::TerminalExecution>,
    pub(super) live_status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum SourceView {
    #[default]
    Disabled,
    Invalid,
    Unavailable,
    Online(Arc<Snapshot>),
    Stale(Arc<Snapshot>),
}

impl Snapshot {
    pub(super) fn identity(&self) -> (&str, &str) {
        (&self.authority_id, &self.epoch)
    }
}

impl SourceView {
    pub(super) fn snapshot(&self) -> Option<&Snapshot> {
        match self {
            Self::Online(snapshot) | Self::Stale(snapshot) => Some(snapshot),
            _ => None,
        }
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn read_source(path: &Path) -> Result<Option<Source>, ()> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(()),
    }
    let file = std::fs::File::open(path).map_err(|_| ())?;
    let mut text = String::new();
    file.take((MAX_REGISTRATION + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|_| ())?;
    if text.len() > MAX_REGISTRATION {
        return Err(());
    }
    let source: Source = toml::from_str(&text).map_err(|_| ())?;
    crate::remote::validate_remote_target(&source.target).map_err(|_| ())?;
    for path in [&source.executable, &source.config] {
        if !path.starts_with('/') || path.len() > 4096 || path.chars().any(char::is_control) {
            return Err(());
        }
    }
    if !valid_id(&source.authority_id)
        || !valid_id(&source.epoch)
        || source.project_id.as_deref().is_some_and(|id| !valid_id(id))
    {
        return Err(());
    }
    Ok(Some(source))
}

fn decode(bytes: &[u8], source: &Source) -> Option<Snapshot> {
    if bytes.len() > MAX_SNAPSHOT {
        return None;
    }
    let snapshot: Snapshot = serde_json::from_slice(bytes).ok()?;
    if snapshot.schema_version != 1
        || snapshot.authority_id != source.authority_id
        || snapshot.epoch != source.epoch
        || snapshot.source_revision.len() != 64
        || !snapshot
            .source_revision
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || snapshot.projects.len() > MAX_PROJECTS
        || source.project_id.as_ref().is_some_and(
            |id| !matches!(snapshot.projects.as_slice(), [project] if project.project_id == *id),
        )
    {
        return None;
    }
    let mut projects = std::collections::HashSet::new();
    if !snapshot.projects.iter().all(|project| {
        valid_id(&project.project_id)
            && projects.insert(&project.project_id)
            && valid_project(project)
    }) {
        return None;
    }
    Some(snapshot)
}

fn valid_project(project: &Project) -> bool {
    if !valid_id(&project.supervisor.supervisor_id)
        || project.tasks.len() > 200
        || project.workers.len() > 4000
    {
        return false;
    }
    let mut tasks = std::collections::HashSet::new();
    let mut attempts = std::collections::HashSet::new();
    project
        .tasks
        .iter()
        .all(|task| valid_id(&task.task_id) && tasks.insert(&task.task_id))
        && project.workers.iter().all(|worker| {
            valid_id(&worker.task_id)
                && worker.attempt_number > 0
                && attempts.insert((&worker.task_id, worker.attempt_number))
        })
}

async fn fetch(source: &Source) -> Option<Snapshot> {
    let ssh = crate::remote::RemoteSsh::new_noninteractive(source.target.clone());
    let command = format!(
        "exec {} project-view --config {}",
        crate::remote::shell_quote(&source.executable),
        crate::remote::shell_quote(&source.config)
    );
    let mut child = tokio::process::Command::from(ssh.command())
        .args(["-o", "ClearAllForwardings=yes"])
        .arg(command)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take((MAX_SNAPSHOT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > MAX_SNAPSHOT || !child.wait().await.ok()?.success() {
        return None;
    }
    decode(&bytes, source)
}

pub(super) fn watch(
    path: PathBuf,
    events: tokio::sync::mpsc::Sender<ClientLoopEvent>,
    quit: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        let mut registered = None;
        let mut cache: Option<(Instant, Arc<Snapshot>)> = None;
        let mut previous = SourceView::Disabled;
        while !quit.load(Ordering::Acquire) {
            let read_path = path.clone();
            let Ok(source) = tokio::task::spawn_blocking(move || read_source(&read_path)).await
            else {
                break;
            };
            let current = match source {
                Ok(Some(source)) => {
                    if registered.as_ref() != Some(&source) {
                        cache = None;
                    }
                    let result = tokio::select! {
                        _ = events.closed() => break,
                        result = tokio::time::timeout(Duration::from_secs(6), fetch(&source)) => result,
                    };
                    // Discard a result when the operator changes or removes its registration mid-read.
                    let read_path = path.clone();
                    let still_registered =
                        tokio::task::spawn_blocking(move || read_source(&read_path)).await;
                    if !matches!(still_registered, Ok(Ok(Some(ref current))) if current == &source)
                    {
                        cache = None;
                        registered = None;
                        if previous != SourceView::Disabled {
                            previous = SourceView::Disabled;
                            if events
                                .send(ClientLoopEvent::ProjectSource(previous.clone()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        continue;
                    }
                    registered = Some(source);
                    let now = Instant::now();
                    if let Ok(Some(snapshot)) = result {
                        let snapshot = Arc::new(snapshot);
                        cache = Some((now, snapshot.clone()));
                        SourceView::Online(snapshot)
                    } else if let Some((seen, snapshot)) = &cache {
                        if now.duration_since(*seen) < CACHE_TTL {
                            SourceView::Stale(snapshot.clone())
                        } else {
                            cache = None;
                            SourceView::Unavailable
                        }
                    } else {
                        SourceView::Unavailable
                    }
                }
                absent => {
                    registered = None;
                    cache = None;
                    if absent.is_err() {
                        SourceView::Invalid
                    } else {
                        SourceView::Disabled
                    }
                }
            };
            if current != previous {
                previous = current.clone();
                if events
                    .send(ClientLoopEvent::ProjectSource(current))
                    .await
                    .is_err()
                {
                    break;
                }
            }
            let delay = if previous.snapshot().is_some_and(|snapshot| {
                snapshot.projects.iter().any(|project| {
                    project
                        .workers
                        .iter()
                        .any(|worker| worker.state == "live" && worker.execution.is_some())
                })
            }) {
                LIVE_POLL_INTERVAL
            } else {
                POLL_INTERVAL
            };
            tokio::select! {
                _ = events.closed() => break,
                _ = tokio::time::sleep(delay) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_view_snapshot_rejects_wrong_authority_epoch_and_version() {
        let source = Source {
            target: "test-host".into(),
            executable: "/opt/pi-supervisor".into(),
            config: "/etc/project.json".into(),
            authority_id: "mac-m1".into(),
            epoch: "pilot".into(),
            project_id: Some("spooky".into()),
        };
        let mut data = serde_json::json!({
            "schemaVersion":1, "authorityId":"mac-m1", "epoch":"pilot", "sourceRevision":"a".repeat(64),
            "sourceUpdatedAt":"2026-12-07T07:43:00Z",
            "projects":[{
                "projectId":"spooky", "name":"Spooky", "state":"complete",
                "supervisor":{"supervisorId":"supervisor", "name":"Supervisor"},
                "tasks":[], "workers":[]
            }]
        });
        assert!(decode(&data.to_string().into_bytes(), &source).is_some());
        for (field, invalid) in [
            ("authorityId", serde_json::json!("other")),
            ("epoch", serde_json::json!("previous")),
            ("schemaVersion", serde_json::json!(2)),
        ] {
            let original = std::mem::replace(&mut data[field], invalid);
            assert!(
                decode(&data.to_string().into_bytes(), &source).is_none(),
                "accepted wrong {field}"
            );
            data[field] = original;
        }
        data["projects"][0]["projectId"] = serde_json::json!("other");
        assert!(decode(&data.to_string().into_bytes(), &source).is_none());
        assert!(decode(&vec![b'x'; MAX_SNAPSHOT + 1], &source).is_none());

        let automatic = Source {
            project_id: None,
            ..source
        };
        let projects = data["projects"].as_array_mut().unwrap();
        let mut second = projects[0].clone();
        second["projectId"] = serde_json::json!("spaceship-titanic");
        projects.push(second);
        assert_eq!(
            decode(&data.to_string().into_bytes(), &automatic)
                .unwrap()
                .projects
                .len(),
            2
        );
        data["projects"][1]["projectId"] = data["projects"][0]["projectId"].clone();
        assert!(decode(&data.to_string().into_bytes(), &automatic).is_none());
        data["projects"] = serde_json::json!([]);
        let empty = decode(&data.to_string().into_bytes(), &automatic).unwrap();
        assert_eq!(empty.identity(), ("mac-m1", "pilot"));
    }
}
