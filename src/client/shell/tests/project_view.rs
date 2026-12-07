use super::*;
use crate::client::project_source::{Snapshot, SourceView};

fn source() -> std::sync::Arc<Snapshot> {
    std::sync::Arc::new(serde_json::from_value(serde_json::json!({
        "schemaVersion":1, "authorityId":"mac-m1", "epoch":"pilot", "sourceRevision":"a".repeat(64),
        "sourceUpdatedAt":"2026-12-07T07:43:00Z",
        "projects":[{
            "projectId":"spooky", "name":"Spooky", "state":"complete",
            "supervisor":{"supervisorId":"supervisor-1", "name":"Supervisor One"},
            "tasks":[{"taskId":"train", "name":"Train model", "state":"done"}],
            "workers":[{"taskId":"train", "attemptNumber":1, "machine":"gx10", "state":"historical", "outcome":"failed"}]
        }]
    })).expect("adapter snapshot fixture"))
}

fn click(state: &mut ClientShellState, rect: Rect) -> ClientShellInput {
    assert!(!rect.is_empty());
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::empty(),
    })])
}

#[test]
fn project_view_switch_projects_and_back_without_changing_pane() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let machine_frame = state.compose(106, 30).expect("machine frame");
    let pane = state.focused_pane_id();
    let workspace_count = state.hits.workspaces.len();
    let switch = state.hits.project_switch;
    let menu = state.hits.global_launcher;
    let data = source();
    assert!(frame_rows(&machine_frame)[0].contains("[View]"));

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    let empty = frame_rows(&state.compose(106, 30).expect("unconfigured projects frame"));
    assert!(empty[1].contains("No project source"));
    assert!(state.update_project_source(SourceView::Online(data.clone())));
    let projects = frame_rows(&state.compose(106, 30).expect("projects frame")).join("\n");
    assert_eq!(state.hits.project_switch, switch);
    assert_eq!(state.hits.global_launcher, menu);
    for text in [
        "Projects",
        "Spooky",
        "Supervisor One",
        "Train model",
        "#1 gx10",
    ] {
        assert!(projects.contains(text), "missing {text} in {projects}");
    }
    assert!(state.hits.workspaces.is_empty());
    assert_eq!(state.focused_pane_id(), pane);

    assert!(state.update_project_source(SourceView::Stale(data.clone())));
    let stale = frame_rows(&state.compose(106, 30).expect("stale frame")).join("\n");
    assert!(stale.contains("Stale") && stale.contains("Spooky"));
    let fold = state.hits.project_folds[0].0;
    assert!(click(&mut state, fold).repaint);
    assert!(state.update_project_source(SourceView::Online(data)));
    let recovered = frame_rows(&state.compose(106, 30).expect("recovered frame")).join("\n");
    assert!(
        recovered.contains("Spooky")
            && !recovered.contains("Train model")
            && !recovered.contains("Stale")
    );

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    state.compose(106, 30).expect("machine frame restored");
    assert_eq!(state.hits.workspaces.len(), workspace_count);
    assert_eq!(state.focused_pane_id(), pane);
}

#[test]
fn project_view_shows_workspaces_without_verified_links_under_others() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    let mut current = snapshot();
    current.workspaces[0].label = "Notes workspace".into();
    state.set_snapshot(Box::new(current));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("spaces frame");
    let switch = state.hits.project_switch;
    assert!(click(&mut state, switch).repaint);
    assert!(state.update_project_source(SourceView::Online(source())));

    let frame = frame_rows(&state.compose(106, 30).expect("folded others frame")).join("\n");
    assert!(frame.contains("▸ Others") && !frame.contains("Notes workspace"));
    let (others, _) = state
        .hits
        .project_folds
        .iter()
        .last()
        .copied()
        .expect("Others hit");
    let input = click(&mut state, others);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    let frame = frame_rows(&state.compose(106, 30).expect("expanded others frame")).join("\n");
    assert!(frame.contains("▾ Others") && frame.contains("Notes workspace"));
    assert!(frame.contains("No verified Project"));
    assert!(state.hits.workspaces.is_empty());
}
