use super::*;
use crate::client::project_source::{Snapshot, SourceView};

fn source() -> std::sync::Arc<Snapshot> {
    std::sync::Arc::new(serde_json::from_value(serde_json::json!({
        "schemaVersion":1, "authorityId":"mac-m1", "epoch":"pilot", "sourceRevision":"a".repeat(64),
        "sourceUpdatedAt":"2026-12-07T07:43:00Z",
        "projects":[{
            "projectId":"spooky", "name":"Spooky", "state":"complete",
            "supervisor":{"supervisorId":"supervisor-1", "name":"Supervisor One"},
            "tasks":[
                {"taskId":"train", "name":"Train model", "state":"done"},
                {"taskId":"check", "name":"Check", "state":"pending"}
            ],
            "workers":[
                {"taskId":"train", "attemptNumber":1, "machine":"gx10", "state":"historical", "outcome":"failed"},
                {"taskId":"train", "attemptNumber":2, "machine":"leon", "state":"unverified"},
                {"taskId":"old", "attemptNumber":1, "machine":"gx10", "state":"historical", "outcome":"done"}
            ]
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
    let mut data = source();
    let project = &mut std::sync::Arc::get_mut(&mut data).unwrap().projects[0];
    project.state = "active".into();
    project.tasks[0].state = "working".into();
    project.workers[0].state = "live".into();
    project.workers[0].live_status = Some("working".into());
    project.workers[0].execution = Some(crate::api::schema::TerminalExecution {
        owner_core_id: "core".into(),
        terminal_address: "t1".into(),
        holder_instance: "holder".into(),
        program_instance: "program".into(),
    });
    assert!(frame_rows(&machine_frame)[0].contains("[View]"));

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    let empty = frame_rows(&state.compose(106, 30).expect("unconfigured projects frame"));
    assert!(empty[1].contains("No project source"));
    assert!(state.update_project_source(SourceView::Online(data.clone())));
    let project_rows = frame_rows(&state.compose(106, 30).expect("projects frame"));
    let expected_tree = [
        " ▾ Spooky",
        " └─ ▾ Supervisor One",
        "    └─ ◐ Train model",
        "       └─ ● #1 gx10",
    ];
    for (row, prefix) in project_rows[1..].iter().zip(expected_tree) {
        assert!(row.starts_with(prefix), "expected {prefix:?} in {row:?}");
    }
    assert_eq!(state.hits.project_switch, switch);
    assert_eq!(state.hits.global_launcher, menu);
    assert!(state.hits.workspaces.is_empty());
    assert_eq!(state.focused_pane_id(), pane);

    assert!(!project_rows.join("\n").contains("#2 leon"));
    let fold = state.hits.project_folds[0].0;
    assert!(click(&mut state, fold).repaint);
    assert!(state.update_project_source(SourceView::Stale(data.clone())));
    let stale = frame_rows(&state.compose(106, 30).expect("stale frame")).join("\n");
    assert!(stale.contains("Stale") && !stale.contains("Spooky"));
    assert!(state.update_project_source(SourceView::Online(data)));
    let recovered = frame_rows(&state.compose(106, 30).expect("recovered frame")).join("\n");
    assert!(
        recovered.contains("Spooky")
            && !recovered.contains("Train model")
            && !recovered.contains("Stale")
    );

    assert!(state.update_project_source(SourceView::Online(source())));
    let finished =
        frame_rows(&state.compose(106, 30).expect("completed projects frame")).join("\n");
    assert!(finished.contains("No live Workers") && !finished.contains("Spooky"));

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    state.compose(106, 30).expect("machine frame restored");
    assert_eq!(state.hits.workspaces.len(), workspace_count);
    assert_eq!(state.focused_pane_id(), pane);
}

#[test]
fn project_view_folds_each_discovered_project_independently() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("machine frame");
    let switch = state.hits.project_switch;
    assert!(click(&mut state, switch).repaint);
    let mut data = source();
    let projects = &mut std::sync::Arc::get_mut(&mut data).unwrap().projects;
    projects[0].workers[0].state = "live".into();
    projects[0].workers[0].execution = Some(crate::api::schema::TerminalExecution {
        owner_core_id: "core".into(),
        terminal_address: "t1".into(),
        holder_instance: "holder".into(),
        program_instance: "program".into(),
    });
    let mut second = projects[0].clone();
    second.project_id = "spaceship-titanic".into();
    second.name = "Spaceship Titanic".into();
    second.supervisor.name = "Ship Supervisor".into();
    projects.push(second);
    state.update_project_source(SourceView::Online(data.clone()));
    state.compose(106, 30).expect("discovered projects");
    let first = state.hits.project_folds[0].0;
    assert!(click(&mut state, first).repaint);
    let frame = frame_rows(&state.compose(106, 30).expect("one folded project")).join("\n");
    assert!(frame.contains("▸ Spooky") && !frame.contains("Supervisor One"));
    assert!(
        frame.contains("▾ Spaceship Titanic") && frame.contains("Ship Supervisor"),
        "{frame}"
    );
    let mut empty = (*data).clone();
    empty.projects.clear();
    state.update_project_source(SourceView::Online(std::sync::Arc::new(empty)));
    let frame = frame_rows(&state.compose(106, 30).expect("empty catalog")).join("\n");
    assert!(frame.contains("No live Workers") && !frame.contains("Spaceship Titanic"));
}

#[test]
fn project_view_only_clicks_a_verified_live_execution() {
    use crate::api::schema::{Method, TerminalExecution};

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.set_endpoint_methods(Some(vec!["pane.focus_execution".into()]));
    state.compose(106, 30).expect("machine frame");
    let switch = state.hits.project_switch;
    assert!(click(&mut state, switch).repaint);
    let mut data = source();
    let worker = &mut std::sync::Arc::get_mut(&mut data).unwrap().projects[0].workers[0];
    let execution = TerminalExecution {
        owner_core_id: "core".into(),
        terminal_address: "t1".into(),
        holder_instance: "holder".into(),
        program_instance: "program".into(),
    };
    worker.state = "live".into();
    worker.execution = Some(execution.clone());
    worker.live_status = Some("working".into());
    assert!(state.update_project_source(SourceView::Online(data.clone())));
    state.compose(106, 30).expect("live projects frame");
    let hit = state.hits.project_workers[0].0;
    let click_result = click(&mut state, hit);
    assert!(
        matches!(&click_result.actions[..], [ClientShellAction::Endpoint { request, .. }]
        if matches!(&request.method, Method::PaneFocusExecution(target) if target == &execution))
    );

    assert!(state.update_project_source(SourceView::Stale(data)));
    state.compose(106, 30).expect("stale projects frame");
    assert!(state.hits.project_workers.is_empty());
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
    assert!(frame.contains("▾ Others") && frame.contains("└─ Notes workspace"));
    assert!(frame.contains("No verified Project"));
    assert!(state.hits.workspaces.is_empty());
}
