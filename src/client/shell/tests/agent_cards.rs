use super::*;
use crate::protocol::{ClientShellAgent, ClientShellPane};

fn card_agent(pane_id: &str, status: AgentStatus, seq: u64) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: pane_id.into(),
        workspace_id: "ws_1".into(),
        tab_id: "tab_1".into(),
        name: Some(format!("agent-{pane_id}")),
        display_agent: None,
        agent: Some("codex".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: status,
        state_change_seq: seq,
        state_labels: Vec::new(),
        tokens: Vec::new(),
        focused: pane_id == "pane_1",
    }
}

/// Four agents in panel order a, b, c, d on panes pane_1..pane_4.
fn card_snapshot(statuses: [AgentStatus; 4]) -> ClientShellSnapshot {
    let mut projected = snapshot();
    let template = projected.panes[0].clone();
    projected.panes = (1..=4)
        .map(|index| ClientShellPane {
            pane_id: format!("pane_{index}"),
            focused: index == 1,
            ..template.clone()
        })
        .collect();
    projected.agents = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| card_agent(&format!("pane_{}", index + 1), *status, index as u64))
        .collect();
    projected
}

fn sidebar_text(state: &mut ClientShellState) -> String {
    let frame = state.compose(100, 30).expect("frame");
    frame_rows(&frame)
        .into_iter()
        .map(|row| row.chars().take(40).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn attention_agents_lead_and_stashed_agents_trail_the_panel() {
    let projected = card_snapshot([
        AgentStatus::Idle,
        AgentStatus::Done,
        AgentStatus::Idle,
        AgentStatus::Blocked,
    ]);
    let mut presentation = super::super::endpoint_agent_state::EndpointAgentPresentation::default();
    presentation.set_stashed(Some(&HashSet::from(["pane_3".to_owned()])));
    let order = |attention_first| {
        super::super::agent_sidebar::ordered_agent_pane_ids(
            &projected,
            crate::config::AgentPanelSortConfig::Spaces,
            Some(&presentation),
            attention_first,
        )
    };

    assert_eq!(order(true), ["pane_2", "pane_4", "pane_1", "pane_3"]);
    assert_eq!(order(false), ["pane_1", "pane_2", "pane_4", "pane_3"]);
}

#[test]
fn stashed_agents_never_need_attention() {
    use super::super::agent_sidebar::needs_attention;
    assert!(needs_attention(AgentStatus::Done, false));
    assert!(needs_attention(AgentStatus::Blocked, false));
    assert!(!needs_attention(AgentStatus::Blocked, true));
    assert!(!needs_attention(AgentStatus::Working, false));
    assert!(!needs_attention(AgentStatus::Idle, false));
}

#[test]
fn next_attention_target_cycles_from_the_focused_agent() {
    use super::super::agent_attention::{next_attention_target, AttentionTarget};
    let target = |pane_id: &str| AttentionTarget {
        endpoint_id: ClientEndpointId::Local,
        pane_id: pane_id.into(),
    };
    let targets = vec![target("pane_2"), target("pane_4")];
    let local = ClientEndpointId::Local;

    assert_eq!(
        next_attention_target(&targets, &local, Some("pane_1")),
        Some(&targets[0])
    );
    assert_eq!(
        next_attention_target(&targets, &local, Some("pane_2")),
        Some(&targets[1])
    );
    assert_eq!(
        next_attention_target(&targets, &local, Some("pane_4")),
        Some(&targets[0])
    );
    assert_eq!(next_attention_target(&[], &local, None), None);
}

#[test]
fn next_attention_action_focuses_the_first_blocked_agent_and_skips_stashed() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(card_snapshot([
        AgentStatus::Idle,
        AgentStatus::Blocked,
        AgentStatus::Idle,
        AgentStatus::Blocked,
    ])));
    state.set_pane_surface(surface());
    state.toggle_stashed_agent(&ClientEndpointId::Local, "pane_2");

    let mut outcome = ClientShellInput::default();
    assert!(state.handle_agent_attention_action(
        crate::input::KeybindAction::NextAttentionAgent,
        &mut outcome
    ));
    let [ClientShellAction::Endpoint { request, .. }] = &outcome.actions[..] else {
        panic!("attention jump should focus through the endpoint API");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::PaneFocus(target) if target.pane_id == "pane_4"
    ));
}

#[test]
fn toggle_stash_parks_the_focused_agent_and_restores_it() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(card_snapshot([AgentStatus::Blocked; 4])));
    state.set_pane_surface(surface());
    let stashed = |state: &ClientShellState| {
        state
            .stashed_agents
            .get(&ClientEndpointId::Local)
            .is_some_and(|panes| panes.contains("pane_1"))
    };

    let mut outcome = ClientShellInput::default();
    assert!(state.handle_agent_attention_action(
        crate::input::KeybindAction::ToggleStashAgent,
        &mut outcome
    ));
    assert!(outcome.repaint);
    assert!(stashed(&state));
    assert!(state.endpoints[0].agent_presentation.is_stashed("pane_1"));

    let mut outcome = ClientShellInput::default();
    state
        .handle_agent_attention_action(crate::input::KeybindAction::ToggleStashAgent, &mut outcome);
    assert!(!stashed(&state));
    assert!(!state.endpoints[0].agent_presentation.is_stashed("pane_1"));
}

#[test]
fn stashed_agents_load_from_client_preferences() {
    let mut config = ClientShellConfig::from_config(&Config::default());
    config.preferences = serde_json::from_str(
        r#"{"stashed_agents":[{"pane_ids":["pane_3"]},{"profile_id":"not a profile id!","pane_ids":["x"]}]}"#,
    )
    .expect("preferences");
    let state = ClientShellState::new(config);

    assert_eq!(
        state.stashed_agents.get(&ClientEndpointId::Local),
        Some(&HashSet::from(["pane_3".to_owned()]))
    );
    assert_eq!(state.stashed_agents.len(), 1);
}

#[test]
fn cards_frame_agents_and_mark_attention_with_a_heavy_border() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(card_snapshot([
        AgentStatus::Idle,
        AgentStatus::Blocked,
        AgentStatus::Idle,
        AgentStatus::Idle,
    ])));
    state.set_pane_surface(surface());
    let text = sidebar_text(&mut state);

    assert!(text.contains('┏'), "attention card border: {text}");
    assert!(text.contains('┗'), "attention card border: {text}");
    assert!(text.contains('╭'), "regular card border: {text}");
    assert!(text.contains('╰'), "regular card border: {text}");
    let blocked_title = text
        .lines()
        .find(|line| line.contains('┏'))
        .expect("attention title line");
    assert!(blocked_title.contains("client-shell"), "{blocked_title}");
}

#[test]
fn stashed_agents_collapse_to_one_dim_line() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(card_snapshot([AgentStatus::Idle; 4])));
    state.set_pane_surface(surface());
    let before = sidebar_text(&mut state).matches('╭').count();
    state.toggle_stashed_agent(&ClientEndpointId::Local, "pane_2");
    let after = sidebar_text(&mut state);

    assert_eq!(after.matches('╭').count(), before - 1, "{after}");
    let last = after
        .lines()
        .rfind(|line| line.contains("client-shell"))
        .expect("stashed row");
    assert!(last.trim_start().starts_with('z'), "{after}");
}

#[test]
fn number_hints_follow_the_focus_agent_binding() {
    let mut config = Config::default();
    config.keys.focus_agent = crate::config::BindingConfig::one("prefix+alt+1..9");
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(card_snapshot([AgentStatus::Idle; 4])));
    state.set_pane_surface(surface());
    let with_hints = sidebar_text(&mut state);
    assert!(with_hints.contains(" 1 ╮"), "{with_hints}");
    assert!(with_hints.contains(" 4 ╮"), "{with_hints}");

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(card_snapshot([AgentStatus::Idle; 4])));
    state.set_pane_surface(surface());
    let without_hints = sidebar_text(&mut state);
    assert!(!without_hints.contains(" 1 ╮"), "{without_hints}");
}

#[test]
fn disabled_cards_keep_the_compact_row_layout() {
    let mut config = Config::default();
    config.ui.sidebar.agents.cards.enabled = false;
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(card_snapshot([AgentStatus::Blocked; 4])));
    state.set_pane_surface(surface());
    let text = sidebar_text(&mut state);

    assert!(!text.contains('┏'), "{text}");
    assert!(!text.contains('╭'), "{text}");
}

fn navigator_state(statuses: [AgentStatus; 4]) -> ClientShellState {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    let mut projected = card_snapshot(statuses);
    projected.agents[1].terminal_title_stripped = Some("fixing the sim harness".into());
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    state
}

fn navigator_selection(state: &ClientShellState) -> Option<String> {
    match state.overlay.as_ref() {
        Some(ClientShellOverlay::Navigator(navigator)) => match navigator.selected.as_ref() {
            Some(ClientNavigatorTarget::Pane { pane_id, .. }) => Some(pane_id.clone()),
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn navigator_opens_on_the_waiting_agent_and_shows_what_it_is_doing() {
    let mut state = navigator_state([
        AgentStatus::Idle,
        AgentStatus::Blocked,
        AgentStatus::Working,
        AgentStatus::Idle,
    ]);
    state.open_navigator_overlay();
    assert_eq!(navigator_selection(&state).as_deref(), Some("pane_2"));

    let frame = state.compose(140, 30).expect("frame");
    let text = frame_rows(&frame).join("\n");
    assert!(text.contains("1 need you"), "{text}");
    assert!(text.contains("— fixing the sim harness"), "{text}");
}

#[test]
fn navigator_opens_on_the_focused_pane_when_nothing_waits() {
    let mut state = navigator_state([AgentStatus::Idle; 4]);
    state.open_navigator_overlay();
    assert_eq!(navigator_selection(&state).as_deref(), Some("pane_1"));
}

#[test]
fn navigator_attention_filter_lists_only_unstashed_waiting_agents() {
    let mut state = navigator_state([
        AgentStatus::Blocked,
        AgentStatus::Blocked,
        AgentStatus::Working,
        AgentStatus::Blocked,
    ]);
    state.toggle_stashed_agent(&ClientEndpointId::Local, "pane_4");
    state.open_navigator_overlay();
    let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_mut() else {
        panic!("navigator should be open");
    };
    navigator.filter = Some(ClientNavigatorFilter::Attention);
    let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_ref() else {
        panic!("navigator should be open");
    };
    let panes = super::super::render::client_navigator_rows(
        &state.endpoints,
        &state.active_endpoint_id,
        navigator,
    )
    .into_iter()
    .filter_map(|row| match row.target {
        ClientNavigatorTarget::Pane { pane_id, .. } => Some(pane_id),
        _ => None,
    })
    .collect::<Vec<_>>();
    assert_eq!(panes, ["pane_1", "pane_2"]);
}
