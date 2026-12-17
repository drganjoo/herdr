use super::*;
use crate::input::TerminalKey;

fn click(state: &mut ClientShellState, area: Rect) -> ClientShellInput {
    state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    })])
}

fn list(state: &ClientShellState) -> &ClientTodoOverlay {
    let Some(ClientShellOverlay::Todo(list)) = state.overlay.as_ref() else {
        panic!("expected to-do list");
    };
    list
}

#[test]
fn todo_list_shortcuts_open_the_overlay_and_stay_out_of_the_pane() {
    let remapped: Config =
        toml::from_str("[keys]\ntodo_list = \"prefix+u\"\n").expect("remapped shortcut");
    let mut zellij = Config::default();
    zellij.ui.zellij_keymap = true;

    for (config, prefix, key) in [
        (Config::default(), 0x02, b't'),
        (remapped, 0x02, b'u'),
        (zellij, 0x0f, b't'),
    ] {
        let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
        state.set_snapshot(Box::new(snapshot()));
        let outcome = state.handle_input_bytes(&[prefix, key]);
        assert_eq!(list(&state).folder, "/repo");
        assert!(outcome.repaint);
        assert!(outcome.actions.is_empty() && outcome.requests.is_empty());
    }
}

#[test]
fn folder_todos_persist_and_route_pane_navigation_from_the_menu() {
    let root = std::env::temp_dir().join(format!(
        "herdr-todos-{}",
        crate::client::endpoint::ProfileId::generate()
    ));
    let config = || {
        ClientShellConfig::from_config(&Config::default())
            .with_preferences_path(root.join("chrome.json"))
    };
    let mut state = ClientShellState::new(config());
    let original = snapshot();
    state.set_snapshot(Box::new(original.clone()));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("shell");
    let launcher = state.hits.global_launcher;
    click(&mut state, launcher);
    state.compose(106, 30).expect("main menu");
    let todo_index = global_menu::global_menu_items(&original)
        .iter()
        .position(|(label, _)| *label == "to-do list")
        .expect("to-do menu entry");
    let menu_row = state.hits.global_menu_rows[todo_index].0;
    click(&mut state, menu_row);
    assert_eq!(list(&state).folder, "/repo");

    let frame = state.compose(106, 30).expect("to-do list");
    assert!(frame_rows(&frame).join("\n").contains("No to-do items"));
    let add = state.hits.todo.actions[0].0;
    click(&mut state, add);
    assert!(state
        .compose(106, 30)
        .expect("to-do editor")
        .cursor
        .is_some());
    state.handle_raw_events(vec![RawInputEvent::Paste("  Review\r\nchanges  ".into())]);
    state.handle_input_bytes(b"\r");
    assert_eq!(list(&state).items[0].text, "Review changes");
    assert!(list(&state).items[0].pane.is_none());
    assert!(state.handle_input_bytes(b"\r").actions.is_empty());
    state.handle_input_bytes(b"l");
    assert!(list(&state).items[0].pane.is_some());

    let mut another_pane = original.clone();
    another_pane.revision += 1;
    let mut pane = another_pane.panes[0].clone();
    another_pane.panes[0].focused = false;
    pane.pane_id = "pane_2".into();
    another_pane.focused_pane_id = Some(pane.pane_id.clone());
    another_pane.panes.push(pane);

    let mut restored = ClientShellState::new(config());
    restored.set_snapshot(Box::new(another_pane.clone()));
    restored.open_todo_overlay();
    let outcome = restored.handle_input_bytes(b"\r");
    assert!(
        matches!(&outcome.actions[..], [ClientShellAction::Endpoint { request, .. }]
        if matches!(&request.method, crate::api::schema::Method::PaneFocus(params)
            if params.pane_id == "pane_1"))
    );
    assert!(restored.overlay.is_none());

    another_pane.revision += 1;
    another_pane.panes[1].foreground_cwd = Some("/other".into());
    restored.set_snapshot(Box::new(another_pane));
    restored.open_todo_overlay();
    assert!(list(&restored).items.is_empty());

    let mut restarted = original;
    restarted.boot_id = "boot-2".into();
    let mut restored = ClientShellState::new(config());
    restored.set_snapshot(Box::new(restarted));
    restored.open_todo_overlay();
    assert!(restored.handle_input_bytes(b"\r").actions.is_empty());
    assert_eq!(
        list(&restored).error.as_deref(),
        Some("Linked pane is unavailable")
    );
    restored.handle_raw_events(vec![RawInputEvent::Key(TerminalKey::new(
        KeyCode::Delete,
        KeyModifiers::NONE,
    ))]);
    restored.open_todo_overlay();
    assert!(list(&restored).items.is_empty());
    std::fs::remove_dir_all(root).expect("remove test state");
}
