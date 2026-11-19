//! Attention-first agent actions: jump to agents that need the user and park
//! agents the user wants out of that flow.

use super::*;

/// One agent that needs the user, ordered oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AttentionTarget {
    pub(super) endpoint_id: ClientEndpointId,
    pub(super) pane_id: String,
}

/// Finished or blocked agents on online machines, excluding stashed agents.
/// Blocked agents without a completion time sort first because they are
/// waiting on input; finished agents follow by completion time, oldest first.
pub(super) fn attention_targets(
    endpoints: &[ClientShellEndpoint],
    active_endpoint_id: &ClientEndpointId,
    sort: crate::config::AgentPanelSortConfig,
) -> Vec<AttentionTarget> {
    let mut rows = super::aggregate_navigation::aggregate_agent_rows(
        endpoints,
        active_endpoint_id,
        sort,
        true,
    )
    .into_iter()
    .filter(|row| !row.endpoint.stale())
    .filter(|row| {
        super::agent_sidebar::needs_attention(
            row.agent.agent_status,
            row.endpoint
                .agent_presentation
                .is_stashed(&row.agent.pane_id),
        )
    })
    .enumerate()
    .map(|(panel_index, row)| {
        let completed_at = row
            .endpoint
            .agent_presentation
            .completed_at(&row.agent.pane_id)
            .unwrap_or(0);
        (
            completed_at,
            panel_index,
            AttentionTarget {
                endpoint_id: row.endpoint.endpoint_id.clone(),
                pane_id: row.agent.pane_id.clone(),
            },
        )
    })
    .collect::<Vec<_>>();
    rows.sort_by_key(|(completed_at, panel_index, _)| (*completed_at, *panel_index));
    rows.into_iter().map(|(_, _, target)| target).collect()
}

/// Pick the next attention target after the focused agent, wrapping around.
pub(super) fn next_attention_target<'a>(
    targets: &'a [AttentionTarget],
    active_endpoint_id: &ClientEndpointId,
    focused_pane_id: Option<&str>,
) -> Option<&'a AttentionTarget> {
    let current = targets.iter().position(|target| {
        &target.endpoint_id == active_endpoint_id
            && Some(target.pane_id.as_str()) == focused_pane_id
    });
    match current {
        Some(index) => targets.get((index + 1) % targets.len()),
        None => targets.first(),
    }
}

impl ClientShellState {
    pub(super) fn handle_agent_attention_action(
        &mut self,
        action: crate::input::KeybindAction,
        outcome: &mut ClientShellInput,
    ) -> bool {
        use crate::input::KeybindAction;
        match action {
            KeybindAction::NextAttentionAgent => {
                let targets = attention_targets(
                    &self.endpoints,
                    &self.active_endpoint_id,
                    self.config.agent_panel_sort,
                );
                let focused = self
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| snapshot.focused_pane_id.as_deref());
                let Some(target) =
                    next_attention_target(&targets, &self.active_endpoint_id, focused).cloned()
                else {
                    return true;
                };
                if self.focus_or_activate(
                    target.endpoint_id.clone(),
                    ClientEndpointFocusTarget::Pane(target.pane_id.clone()),
                    outcome,
                ) {
                    if target.endpoint_id == self.active_endpoint_id {
                        self.reveal_endpoint_agent(
                            &target.endpoint_id,
                            &target.pane_id,
                            self.hits.agent_body.height,
                        );
                    } else {
                        self.pending_agent_reveal = Some((target.endpoint_id, target.pane_id));
                    }
                    outcome.repaint = true;
                }
                true
            }
            KeybindAction::ToggleStashAgent => {
                let Some(snapshot) = self.snapshot.as_deref() else {
                    return true;
                };
                let Some(pane_id) = snapshot.focused_pane_id.clone() else {
                    return true;
                };
                if !snapshot.agents.iter().any(|agent| agent.pane_id == pane_id) {
                    return true;
                }
                let endpoint_id = self.active_endpoint_id.clone();
                self.toggle_stashed_agent(&endpoint_id, &pane_id);
                self.persist_chrome_preferences(outcome);
                outcome.repaint = true;
                true
            }
            _ => false,
        }
    }
}
