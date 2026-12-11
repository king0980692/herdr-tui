use super::*;
use crate::api::schema::{Method, TerminalExecution};
use crate::client::project_source::{Inventory, SourceView};

const SUPERVISOR_CWD: &str = "/Users/leon/mle-bench-eval/runs/spooky";

fn execution() -> TerminalExecution {
    TerminalExecution {
        owner_core_id: "core".into(),
        terminal_address: "t1nr".into(),
        holder_instance: "holder".into(),
        program_instance: "program".into(),
    }
}

/// hc `terminal.list` records: a Supervisor on mac-m1, its Worker (with or
/// without an execution identity) and an `hc attach` viewer on t490s-wsl.
fn inventory(worker_execution: bool) -> SourceView {
    use sha2::Digest;
    let key: String = sha2::Sha256::digest(SUPERVISOR_CWD.as_bytes())[..4]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let slug = format!("spooky-{key}-a5d6");
    let worktree = format!("/home/u/.pi-supervisor/work/{slug}/wt/a5d6-stacked-style-a1");
    let mut worker = serde_json::json!({
        "address": "t490s-wsl/t1nr",
        "foreground": {"argv": ["pi-bolt", "--approve"], "cwd": worktree},
        "status": {"app": "pi", "state": "working"},
        "labels": {"herdr-native.hidden": "1", "psv.project": slug, "psv.task": "stacked-style"},
    });
    if worker_execution {
        worker["execution"] = serde_json::to_value(execution()).expect("execution json");
    }
    let list = serde_json::json!({"terminals": [
        {"address": "mac-m1/t1j1",
         "foreground": {"argv": ["node", "/Users/leon/.local/bin/pi-supervisor"], "cwd": SUPERVISOR_CWD},
         "status": {"app": "pi", "state": "working"}, "labels": {"herdr-native.hidden": "1"}},
        worker,
        {"address": "t490s-wsl/t1nt", "agent": "pi",
         "foreground": {"argv": ["hc", "attach"], "cwd": worktree}},
        {"address": "t2jw", "agent": "claude-code", "status": "idle", "cwd": "/home/l/coa",
         "labels": {"where": "COA / 1"}},
    ]});
    SourceView::Online(std::sync::Arc::new(Inventory {
        here: "leon".into(),
        terminals: crate::client::project_source::terminals(&list),
    }))
}

fn mouse(
    state: &mut ClientShellState,
    kind: MouseEventKind,
    column: u16,
    row: u16,
) -> ClientShellInput {
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::empty(),
    })])
}

fn click(state: &mut ClientShellState, rect: Rect) -> ClientShellInput {
    assert!(!rect.is_empty());
    mouse(
        state,
        MouseEventKind::Down(MouseButton::Left),
        rect.x,
        rect.y,
    )
}

fn row_of(rows: &[String], needle: &str) -> u16 {
    rows.iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not in {rows:#?}")) as u16
}

fn projects_open(state: &mut ClientShellState) {
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("machine frame");
    let switch = state.hits.project_switch;
    assert!(click(state, switch).repaint);
}

#[test]
fn project_view_switches_to_the_hc_tree_and_back_without_changing_pane() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let machine_frame = state.compose(106, 30).expect("machine frame");
    let pane = state.focused_pane_id();
    let workspace_count = state.hits.workspaces.len();
    let switch = state.hits.project_switch;
    assert!(frame_rows(&machine_frame)[0].contains("[View]"));

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty() && input.requests.is_empty());
    let waiting = frame_rows(&state.compose(106, 30).expect("connecting frame"));
    assert!(waiting[1].contains("Reading hc"), "{waiting:#?}");

    assert!(state.update_project_source(inventory(true)));
    let rows = frame_rows(&state.compose(106, 30).expect("projects frame"));
    let tree = rows.join("\n");
    assert!(tree.contains("▾ mle-bench-eval"), "{tree}");
    assert!(tree.contains("◐ spooky"));
    assert!(tree.contains("\u{e22c} stacked-style"), "{tree}");
    assert!(tree.contains("1 shells/viewers") && !tree.contains("t1nt"));
    assert!(state.hits.workspaces.is_empty());
    assert_eq!(state.focused_pane_id(), pane);

    let input = click(&mut state, switch);
    assert!(input.repaint && input.actions.is_empty());
    state.compose(106, 30).expect("machine frame restored");
    assert_eq!(state.hits.workspaces.len(), workspace_count);
    assert_eq!(state.focused_pane_id(), pane);
}

#[test]
fn project_view_hover_shows_details_and_a_fold_click_hides_children() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    projects_open(&mut state);
    state.update_project_source(inventory(true));
    let rows = frame_rows(&state.compose(106, 30).expect("projects frame"));
    let x = state.hits.project_body.x + 6;
    let worker = row_of(&rows, "stacked-style");

    assert!(mouse(&mut state, MouseEventKind::Moved, x, worker).repaint);
    let hovered = frame_rows(&state.compose(106, 30).expect("hover frame")).join("\n");
    assert!(hovered.contains("t490s-wsl/t1nr · pi"), "{hovered}");
    // Leaving the tree clears the hover without taking the event.
    let away = state.hits.project_body.right() + 5;
    mouse(&mut state, MouseEventKind::Moved, away, worker);
    let cleared = frame_rows(&state.compose(106, 30).expect("left frame")).join("\n");
    assert!(!cleared.contains("t490s-wsl/t1nr · pi"), "{cleared}");

    let run = row_of(&rows, "◐ spooky");
    let input = mouse(&mut state, MouseEventKind::Down(MouseButton::Left), x, run);
    assert!(input.repaint && input.actions.is_empty());
    let folded = frame_rows(&state.compose(106, 30).expect("folded frame")).join("\n");
    assert!(
        folded.contains("◐ spooky") && !folded.contains("stacked-style"),
        "{folded}"
    );
}

#[test]
fn project_view_click_focuses_the_execution_then_opens_it_when_no_pane_has_it() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_endpoint_methods(Some(vec![
        "pane.focus_execution".into(),
        "pane.present_execution".into(),
    ]));
    projects_open(&mut state);
    state.update_project_source(inventory(true));
    let rows = frame_rows(&state.compose(106, 30).expect("projects frame"));
    let x = state.hits.project_body.x + 6;
    let input = mouse(
        &mut state,
        MouseEventKind::Down(MouseButton::Left),
        x,
        row_of(&rows, "stacked-style"),
    );
    let [ClientShellAction::Endpoint { request, .. }] = &input.actions[..] else {
        panic!("expected one focus request, got {:?}", input.actions.len());
    };
    assert!(
        matches!(&request.method, Method::PaneFocusExecution(target) if target == &execution())
    );

    let (_, actions) = state.handle_endpoint_result(
        "boot-1",
        &request.id,
        Err(ClientShellEndpointError {
            code: Some("pane_not_found".into()),
            message: "no direct pane has this hc binding".into(),
        }),
    );
    assert!(
        matches!(&actions[..], [ClientShellAction::Endpoint { request, .. }]
            if matches!(&request.method, Method::PanePresentExecution(params)
                if params.workspace_id == "ws_1" && params.execution == execution())),
        "expected a present request"
    );
    assert!(state.visible_endpoint_notice.is_none());
}

#[test]
fn project_view_terminals_without_an_execution_hover_but_do_not_click() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_endpoint_methods(Some(vec!["pane.focus_execution".into()]));
    projects_open(&mut state);
    state.update_project_source(inventory(false));
    let rows = frame_rows(&state.compose(106, 30).expect("projects frame"));
    let x = state.hits.project_body.x + 6;
    let worker = row_of(&rows, "stacked-style");
    assert!(mouse(&mut state, MouseEventKind::Moved, x, worker).repaint);
    let input = mouse(
        &mut state,
        MouseEventKind::Down(MouseButton::Left),
        x,
        worker,
    );
    assert!(input.actions.is_empty() && input.requests.is_empty());
}

#[test]
fn project_view_keeps_the_last_tree_while_hc_is_unavailable() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    projects_open(&mut state);
    state.update_project_source(inventory(true));
    state.compose(106, 30).expect("projects frame");
    assert!(state.update_project_source(SourceView::Unavailable("hc stopped".into())));
    let frame = frame_rows(&state.compose(106, 30).expect("unavailable frame")).join("\n");
    assert!(frame.contains("hc unavailable") && frame.contains("◐ spooky"));
}
