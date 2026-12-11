//! Client-owned, read-only view of the local hc core's live terminals for the
//! Projects sidebar. Reads `terminal.list` (every machine the core reaches)
//! and `terminal.identity` per terminal (cached; failures retried); it never
//! changes a terminal.

use super::ClientLoopEvent;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const RECONNECT_DELAY: Duration = Duration::from_secs(10);
/// Time one poll may spend resolving identities; the rest waits for the next.
const IDENTITY_BUDGET: Duration = Duration::from_secs(3);
const IDENTITY_TIMEOUT: Duration = Duration::from_secs(2);
/// A terminal whose identity failed (older hc, timeout) is asked again after this.
const IDENTITY_RETRY: Duration = Duration::from_secs(60);

type IdentityKey = (String, Option<u64>);

/// A resolved execution, or when resolving it last failed.
#[derive(Clone, Debug)]
enum Identity {
    Found(Value),
    Failed(Instant),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum SourceView {
    #[default]
    Connecting,
    Online(Arc<Inventory>),
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Inventory {
    /// The local core's own machine name, for its unprefixed addresses.
    pub(super) here: String,
    pub(super) terminals: Vec<project_tree::Terminal>,
}

/// Same terminal while its address and start time match.
fn identity_key(terminal: &project_tree::Terminal) -> IdentityKey {
    (
        terminal.address.clone(),
        terminal.facts.get("created_ms").and_then(Value::as_u64),
    )
}

fn execution(reply: &Value) -> Option<Value> {
    let field = |key: &str| {
        reply
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    Some(json!({
        "owner_core_id": field("owner_core_id")?,
        "terminal_address": field("terminal_address")?,
        "holder_instance": field("holder_instance")?,
        "program_instance": field("program_instance")?,
    }))
}

pub(super) fn terminals(list: &Value) -> Vec<project_tree::Terminal> {
    list.get("terminals")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|record| {
            let mut facts: Map<String, Value> = record.as_object()?.clone();
            let address = facts.remove("address")?.as_str()?.to_owned();
            Some(project_tree::Terminal { address, facts })
        })
        .collect()
}

/// Keys to ask about now: never asked first, then failures past their retry.
fn due(
    keys: &[IdentityKey],
    identities: &HashMap<IdentityKey, Identity>,
    now: Instant,
) -> Vec<IdentityKey> {
    let mut fresh: Vec<_> = keys
        .iter()
        .filter(|k| !identities.contains_key(*k))
        .cloned()
        .collect();
    fresh.extend(keys.iter().filter(|k| {
        matches!(identities.get(*k), Some(Identity::Failed(at)) if now.duration_since(*at) >= IDENTITY_RETRY)
    }).cloned());
    fresh
}

async fn poll(
    client: &crate::hc::Client,
    identities: &mut HashMap<IdentityKey, Identity>,
) -> std::io::Result<Inventory> {
    let mut terminals = terminals(&client.call("terminal.list", json!({})).await?);
    let keys: Vec<_> = terminals.iter().map(identity_key).collect();
    let present: std::collections::HashSet<_> = keys.iter().collect();
    identities.retain(|key, _| present.contains(key));
    if client.hello.methods.contains("terminal.identity") {
        let started = Instant::now();
        for key in due(&keys, identities, started) {
            let left = IDENTITY_BUDGET.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            let call = client.call("terminal.identity", json!({ "terminal": key.0 }));
            let found = tokio::time::timeout(left.min(IDENTITY_TIMEOUT), call)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|reply| execution(&reply));
            // Older routed cores answer needs_update; asked again after IDENTITY_RETRY.
            identities.insert(
                key,
                found.map_or(Identity::Failed(Instant::now()), Identity::Found),
            );
        }
    }
    for terminal in &mut terminals {
        if let Some(Identity::Found(execution)) = identities.get(&identity_key(terminal)) {
            terminal.facts.insert("execution".into(), execution.clone());
        }
    }
    Ok(Inventory {
        here: client.hello.core.name.clone(),
        terminals,
    })
}

pub(super) fn watch(events: tokio::sync::mpsc::Sender<ClientLoopEvent>, quit: Arc<AtomicBool>) {
    tokio::spawn(async move {
        let mut previous = SourceView::Connecting;
        while !quit.load(Ordering::Acquire) {
            let connected = tokio::select! {
                _ = events.closed() => break,
                connected = crate::hc::Client::connect(crate::hc::shared::registry_command()) => connected,
            };
            let client = match connected {
                Ok(client) => client,
                Err(error) => {
                    let view = SourceView::Unavailable(error.to_string());
                    if view != previous {
                        previous = view.clone();
                        if events
                            .send(ClientLoopEvent::ProjectSource(view))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    tokio::time::sleep(RECONNECT_DELAY).await;
                    continue;
                }
            };
            let mut identities = HashMap::new();
            while !quit.load(Ordering::Acquire) {
                let view = match poll(&client, &mut identities).await {
                    Ok(inventory) => SourceView::Online(Arc::new(inventory)),
                    Err(error) => SourceView::Unavailable(error.to_string()),
                };
                let failed = matches!(view, SourceView::Unavailable(_));
                if view != previous {
                    previous = view.clone();
                    if events
                        .send(ClientLoopEvent::ProjectSource(view))
                        .await
                        .is_err()
                    {
                        client.disconnect();
                        return;
                    }
                }
                if failed {
                    client.disconnect();
                    break;
                }
                tokio::select! {
                    _ = events.closed() => {
                        client.disconnect();
                        return;
                    }
                    _ = tokio::time::sleep(POLL_INTERVAL) => {}
                }
            }
            if failed_sleep(&quit).await {
                break;
            }
        }
    });
}

async fn failed_sleep(quit: &AtomicBool) -> bool {
    if quit.load(Ordering::Acquire) {
        return true;
    }
    tokio::time::sleep(RECONNECT_DELAY).await;
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_records_keep_their_facts_and_drop_rows_without_an_address() {
        let list = json!({"terminals": [
            {"address": "mac-m1/t1", "labels": {"psv.task": "x"}, "created_ms": 5},
            {"labels": {}},
        ]});
        let ts = terminals(&list);
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].address, "mac-m1/t1");
        assert_eq!(ts[0].facts["labels"]["psv.task"], "x");
        assert_eq!(identity_key(&ts[0]), ("mac-m1/t1".into(), Some(5)));
    }

    // Opt-in: reads the developer's own local hc core, read-only.
    #[tokio::test]
    #[ignore = "needs a running local hc core"]
    async fn live_local_core_feeds_the_project_tree() {
        let client = crate::hc::Client::connect(crate::hc::shared::registry_command())
            .await
            .expect("connect to the local hc core");
        let mut identities = HashMap::new();
        let inventory = poll(&client, &mut identities).await.expect("terminal.list");
        client.disconnect();
        assert!(!inventory.terminals.is_empty());
        let resolved = inventory
            .terminals
            .iter()
            .filter(|t| t.facts.contains_key("execution"))
            .count();
        let model = project_tree::classify(&inventory.terminals, &inventory.here);
        let view = project_tree::ViewState::requiring_execution();
        eprintln!(
            "here={} terminals={} with execution={resolved}",
            inventory.here,
            inventory.terminals.len()
        );
        for row in project_tree::rows(&model, &view) {
            let text: String = row.spans.iter().map(|(t, _)| t.as_str()).collect();
            eprintln!("{}{text}", if row.clickable { "  " } else { "x " });
        }
    }

    #[test]
    fn an_identity_reply_becomes_an_execution_only_when_complete() {
        let reply = json!({"owner_core_id": "c", "terminal_address": "t1", "holder_instance": "h",
                           "program_instance": "p", "state": "live"});
        assert_eq!(execution(&reply).expect("complete")["owner_core_id"], "c");
        assert!(execution(&json!({"owner_core_id": "c"})).is_none());
    }

    #[test]
    fn identities_are_asked_once_and_failures_again_after_the_retry_delay() {
        let now = Instant::now();
        let key = |a: &str| (a.to_string(), Some(1));
        let identities = HashMap::from([
            (key("found"), Identity::Found(json!({}))),
            (key("failed-now"), Identity::Failed(now)),
            (
                key("failed-long-ago"),
                Identity::Failed(now - IDENTITY_RETRY),
            ),
        ]);
        let keys = ["found", "failed-now", "failed-long-ago", "new"].map(key);
        assert_eq!(
            due(&keys, &identities, now),
            [key("new"), key("failed-long-ago")]
        );
    }
}
