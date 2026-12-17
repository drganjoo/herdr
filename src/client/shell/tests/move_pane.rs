use super::*;
use crate::api::schema::{Method, PaneDirection};

#[test]
fn move_pane_picker_shows_source_and_targets_and_submits_selected_placement() {
    let mut projection = snapshot();
    projection.tabs[0].label = "Firmware".into();
    projection.panes[0].label = Some("Build console".into());
    let mut target_tab = projection.tabs[0].clone();
    target_tab.tab_id = "tab_2".into();
    target_tab.label = "cpp-controls".into();
    target_tab.focused = false;
    projection.tabs.push(target_tab);
    for (id, label) in [("pane_2", "Controls shell"), ("pane_3", "Controls editor")] {
        let mut pane = projection.panes[0].clone();
        pane.pane_id = id.into();
        pane.tab_id = "tab_2".into();
        pane.label = Some(label.into());
        pane.focused = false;
        projection.panes.push(pane);
    }
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projection));
    state.set_pane_surface(surface());

    let opened = state.handle_input_bytes(b"\x02m");
    assert!(opened.repaint && opened.actions.is_empty() && opened.requests.is_empty());
    let frame = state.compose(100, 28).expect("move pane picker");
    let lines = frame_rows(&frame).join("\n");
    for text in [
        "Build console",
        "cpp-controls",
        "Controls editor",
        "Top (k)",
    ] {
        assert!(lines.contains(text), "missing {text}");
    }
    assert_eq!(state.hits.move_pane.targets.len(), 2);

    state.handle_input_bytes(b"\x1b[B");
    state.handle_input_bytes(b"k");
    let moved = state.handle_input_bytes(b"\r");
    assert!(matches!(
        moved.actions.as_slice(),
        [ClientShellAction::Endpoint { request, .. }]
        if matches!(&request.method, Method::PaneMoveAdjacent(params)
            if params.pane_id == "pane_1" && params.tab_id == "tab_2"
                && params.target_pane_id.as_deref() == Some("pane_3")
                && params.direction == PaneDirection::Up && params.focus)
    ));
    assert!(moved.requests.is_empty());
    assert!(state.overlay.is_none());
}
