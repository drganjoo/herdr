use super::render::put_text;
use super::*;

pub(super) fn render_collapsed(
    buffer: &mut Buffer,
    area: Rect,
    endpoints: &[ClientShellEndpoint],
    active_endpoint_id: &ClientEndpointId,
    config: &ClientShellConfig,
    hits: &mut ShellHitMap,
) {
    let rows = agent_rows(endpoints, active_endpoint_id, config);
    for (index, row) in rows.into_iter().take(area.height as usize).enumerate() {
        let rect = Rect::new(area.x, area.y + index as u16, area.width, 1);
        if row.agent.focused {
            buffer.set_style(rect, Style::default().bg(config.palette.active_row_bg));
        }
        let initial = row.machine_label.chars().next().unwrap_or('?');
        put_text(
            buffer,
            rect.x,
            rect.y,
            rect.width,
            &format!(
                "{initial}{}",
                status_icon(row.agent.status, config.status_indicators)
            ),
            Style::default()
                .fg(if row.stale {
                    config.palette.overlay0
                } else {
                    status_color(row.agent.status, &config.palette)
                })
                .add_modifier(if row.stale {
                    Modifier::DIM
                } else {
                    Modifier::empty()
                }),
        );
        hits.endpoint_agents
            .push((rect, row.endpoint_id, row.agent.pane_id));
    }
}

pub(super) fn render_expanded(
    buffer: &mut Buffer,
    area: Rect,
    agent_view_label: Option<&str>,
    endpoints: &[ClientShellEndpoint],
    active_endpoint_id: &ClientEndpointId,
    config: &ClientShellConfig,
    agent_scroll: &mut usize,
    hits: &mut ShellHitMap,
) {
    if !super::agent_sidebar::render_agent_panel_header(
        buffer,
        area,
        agent_view_label,
        config,
        hits,
    ) {
        return;
    }
    let rows = agent_rows(endpoints, active_endpoint_id, config);
    super::agent_sidebar::render_agent_list(
        buffer,
        area,
        &rows,
        agent_view_label.map(|_| " no matching agents"),
        config,
        agent_scroll,
        hits,
        |row| super::agent_sidebar::agent_row_height(&row.agent, config),
        |buffer, rect, row, hits| {
            super::agent_sidebar::render_agent_row(buffer, rect, &row.agent, config);
            if row.stale {
                buffer.set_style(
                    rect,
                    Style::default()
                        .fg(config.palette.overlay0)
                        .add_modifier(Modifier::DIM),
                );
            }
            hits.endpoint_agents
                .push((rect, row.endpoint_id.clone(), row.agent.pane_id.clone()));
        },
    );
}

impl ClientShellState {
    pub(super) fn reveal_endpoint_agent(
        &mut self,
        endpoint_id: &ClientEndpointId,
        pane_id: &str,
        body_height: u16,
    ) {
        if body_height == 0 {
            return;
        }
        let rows = agent_rows(&self.endpoints, &self.active_endpoint_id, &self.config);
        let Some(target) = rows
            .iter()
            .position(|row| &row.endpoint_id == endpoint_id && row.agent.pane_id == pane_id)
        else {
            return;
        };
        let heights = rows
            .iter()
            .map(|row| {
                super::agent_sidebar::agent_row_height(&row.agent, &self.config)
                    .max(1)
                    .min(u16::MAX as usize) as u16
            })
            .collect::<Vec<_>>();
        let mut gaps = vec![self.config.agents.row_gap; rows.len()];
        if let Some(last) = gaps.last_mut() {
            *last = 0;
        }
        self.agent_scroll = super::scroll::list_scroll_start_to_reveal(
            &heights,
            &gaps,
            body_height,
            self.agent_scroll,
            target,
        );
    }
}

struct EndpointAgentRow {
    endpoint_id: ClientEndpointId,
    machine_label: String,
    stale: bool,
    agent: super::agent_sidebar::AgentRow,
}

fn agent_rows(
    endpoints: &[ClientShellEndpoint],
    active_endpoint_id: &ClientEndpointId,
    config: &ClientShellConfig,
) -> Vec<EndpointAgentRow> {
    let now_ms = super::agent_sidebar::unix_now_ms();
    let mut rendered_rows = endpoints
        .iter()
        .filter_map(|endpoint| {
            endpoint.snapshot.as_deref().map(|snapshot| {
                snapshot
                    .agents
                    .iter()
                    .filter_map(|agent| {
                        super::agent_sidebar::agent_row_with_completion(
                            snapshot,
                            &agent.pane_id,
                            config,
                            Some(&endpoint.label),
                            endpoint.agent_presentation.completed_at(&agent.pane_id),
                            now_ms,
                        )
                    })
                    .map(|agent| ((endpoint.endpoint_id.clone(), agent.pane_id.clone()), agent))
                    .collect::<Vec<_>>()
            })
        })
        .flatten()
        .collect::<HashMap<_, _>>();

    super::aggregate_navigation::aggregate_agent_rows(
        endpoints,
        active_endpoint_id,
        config.agent_panel_sort,
        config.agents.cards.attention_first,
    )
    .into_iter()
    .filter_map(|row| {
        let key = (row.endpoint.endpoint_id.clone(), row.agent.pane_id.clone());
        let mut agent = rendered_rows.remove(&key)?;
        agent.focused &= row.endpoint.endpoint_id == active_endpoint_id;
        agent.stashed = row
            .endpoint
            .agent_presentation
            .is_stashed(&row.agent.pane_id);
        Some(EndpointAgentRow {
            endpoint_id: row.endpoint.endpoint_id.clone(),
            machine_label: row.endpoint.label.to_owned(),
            stale: row.endpoint.stale(),
            agent,
        })
    })
    .collect::<Vec<_>>()
    .into_iter()
    .scan(0usize, |online_index, mut row| {
        // `focus_agent` indexes online agents only, so hints skip stale rows.
        if !row.stale && !config.keybinds.keybinds.focus_agent.is_empty() {
            *online_index += 1;
            row.agent.hint = (*online_index <= 9).then_some(*online_index);
        }
        Some(row)
    })
    .collect()
}

impl ClientShellState {
    /// Light up the sidebar card of the agent selected in the navigator, in
    /// the navigator's selection colour, so the two can be matched at a
    /// glance.
    pub(super) fn highlight_navigator_card(
        &self,
        buffer: &mut Buffer,
        navigator: &ClientNavigatorOverlay,
    ) {
        let rows = super::aggregate_navigation::navigator_rows(
            &self.endpoints,
            &self.active_endpoint_id,
            navigator,
        );
        let Some(ClientNavigatorTarget::Pane {
            endpoint_id,
            pane_id,
        }) = super::aggregate_navigation::selected_navigator_target(&rows, navigator)
        else {
            return;
        };
        let card = self
            .hits
            .endpoint_agents
            .iter()
            .find(|(_, endpoint, pane)| *endpoint == endpoint_id && *pane == pane_id)
            .map(|(rect, _, _)| *rect)
            .or_else(|| {
                (endpoint_id == self.active_endpoint_id)
                    .then(|| {
                        self.hits
                            .agents
                            .iter()
                            .find(|(_, pane)| *pane == pane_id)
                            .map(|(rect, _)| *rect)
                    })
                    .flatten()
            });
        let Some(card) = card.map(|rect| rect.intersection(buffer.area)) else {
            return;
        };
        let palette = &self.config.palette;
        let text = match palette.panel_bg {
            ratatui::style::Color::Reset => palette.surface_dim,
            color => color,
        };
        buffer.set_style(card, Style::default().bg(palette.accent).fg(text));
    }
}
