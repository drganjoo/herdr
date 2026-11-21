use std::collections::HashMap;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Widget},
};

use super::*;

pub(super) struct AgentRow {
    pub(super) pane_id: String,
    pub(super) status: crate::api::schema::AgentStatus,
    pub(super) focused: bool,
    pub(super) rows: Vec<Vec<crate::ui::ResolvedToken>>,
    pub(super) recently_completed: bool,
    pub(super) completion_highlight: bool,
    /// Inside the pulse window and currently in the "lit" phase.
    pub(super) flash_on: bool,
    /// Inside the pulse window at all (lit or dark phase).
    pub(super) flashing: bool,
    pub(super) stashed: bool,
    /// 1-based `focus_agent` hint shown on the card, when that binding exists.
    pub(super) hint: Option<usize>,
}

impl AgentRow {
    pub(super) fn needs_attention(&self) -> bool {
        needs_attention(self.status, self.stashed)
    }

    /// Blocked on the user (a question or permission prompt): keep the
    /// highlight steady until it is answered instead of fading like a finish.
    pub(super) fn awaiting_input(&self) -> bool {
        self.status == crate::api::schema::AgentStatus::Blocked && !self.stashed
    }
}

const FLASH_PHASE_MS: u64 = 500;
/// Pane token the server's summarizer writes (see `app::agent_summary`).
const SUMMARY_TOKEN: &str = "summary";

/// Lines an agent entry occupies in the panel.
pub(super) fn agent_row_height(row: &AgentRow, config: &ClientShellConfig) -> usize {
    let content = row.rows.len().max(1);
    if !config.agents.cards.enabled {
        content
    } else if row.stashed {
        1
    } else {
        // The first content row sits inside the top border.
        content + 1
    }
}

/// Apply per-panel facts the row builder cannot see: stash state and the
/// `focus_agent` hint for the entry's position in the panel.
pub(super) fn decorate_agent_rows<'a>(
    rows: impl Iterator<Item = (&'a mut AgentRow, bool)>,
    config: &ClientShellConfig,
) {
    let hints = !config.keybinds.keybinds.focus_agent.is_empty();
    for (index, (row, stashed)) in rows.enumerate() {
        row.stashed = stashed;
        row.hint = (hints && index < 9).then_some(index + 1);
    }
}

/// Group rank used by the agent panel: agents that need the user first (when
/// enabled), then everything else, then stashed agents.
pub(super) fn attention_group(
    status: crate::api::schema::AgentStatus,
    stashed: bool,
    attention_first: bool,
) -> u8 {
    use crate::api::schema::AgentStatus;
    if stashed {
        2
    } else if attention_first && matches!(status, AgentStatus::Done | AgentStatus::Blocked) {
        0
    } else {
        1
    }
}

pub(super) fn needs_attention(status: crate::api::schema::AgentStatus, stashed: bool) -> bool {
    attention_group(status, stashed, true) == 0
}

pub(super) fn ordered_agent_pane_ids(
    snapshot: &ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
    presentation: Option<&super::endpoint_agent_state::EndpointAgentPresentation>,
    attention_first: bool,
) -> Vec<String> {
    let mut agents = if snapshot.agent_view_label.is_some() {
        snapshot
            .agent_order
            .iter()
            .filter_map(|pane_id| {
                snapshot
                    .agents
                    .iter()
                    .find(|agent| agent.pane_id == pane_id.as_str())
            })
            .collect::<Vec<_>>()
    } else {
        let mut agents = snapshot.agents.iter().collect::<Vec<_>>();
        if sort == crate::config::AgentPanelSortConfig::Priority {
            agents.sort_by_key(|agent| {
                (
                    std::cmp::Reverse(status_priority(agent.agent_status)),
                    std::cmp::Reverse(agent.state_change_seq),
                )
            });
        }
        agents
    };
    // A server-ordered agent view is the user's explicit choice; only stash
    // overrides it.
    let attention_first = attention_first && snapshot.agent_view_label.is_none();
    agents.sort_by_key(|agent| {
        attention_group(
            agent.agent_status,
            presentation.is_some_and(|state| state.is_stashed(&agent.pane_id)),
            attention_first,
        )
    });
    agents
        .into_iter()
        .map(|agent| agent.pane_id.clone())
        .collect()
}

// Keep the completion projection separate from the frozen snapshot and render hit state.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_agent_panel(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    agent_scroll: &mut usize,
    hits: &mut ShellHitMap,
    presentation: Option<&super::endpoint_agent_state::EndpointAgentPresentation>,
) {
    if !render_agent_panel_header(
        buffer,
        area,
        snapshot.agent_view_label.as_deref(),
        config,
        hits,
    ) {
        return;
    }

    let now_ms = unix_now_ms();
    let rows = ordered_agent_pane_ids(
        snapshot,
        config.agent_panel_sort,
        presentation,
        config.agents.cards.attention_first,
    )
    .into_iter()
    .filter_map(|pane_id| {
        agent_row_with_completion(
            snapshot,
            &pane_id,
            config,
            None,
            presentation.and_then(|state| state.completed_at(&pane_id)),
            now_ms,
        )
    })
    .collect::<Vec<_>>();
    let mut rows = rows;
    decorate_agent_rows(
        rows.iter_mut().map(|row| {
            let stashed = presentation.is_some_and(|state| state.is_stashed(&row.pane_id));
            (row, stashed)
        }),
        config,
    );
    render_agent_list(
        buffer,
        area,
        &rows,
        snapshot
            .agent_view_label
            .as_ref()
            .map(|_| " no matching agents"),
        config,
        agent_scroll,
        hits,
        |row| agent_row_height(row, config),
        |buffer, rect, row, hits| {
            hits.agents.push((rect, row.pane_id.clone()));
            render_agent_row(buffer, rect, row, config);
        },
    );
}

pub(super) fn render_agent_panel_header(
    buffer: &mut Buffer,
    area: Rect,
    agent_view_label: Option<&str>,
    config: &ClientShellConfig,
    hits: &mut ShellHitMap,
) -> bool {
    if area.height == 0 {
        return false;
    }
    put_text(
        buffer,
        area.x,
        area.y,
        area.width,
        &"─".repeat(area.width as usize),
        Style::default().fg(config.palette.surface_dim),
    );
    if area.height < 2 {
        return false;
    }
    put_text(
        buffer,
        area.x,
        area.y + 1,
        area.width,
        " agents",
        Style::default()
            .fg(config.palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );
    let sort_label = agent_view_label.unwrap_or(match config.agent_panel_sort {
        crate::config::AgentPanelSortConfig::Spaces => "grouped",
        crate::config::AgentPanelSortConfig::Priority => "priority",
    });
    let sort_width = display_width(sort_label).min(area.width as usize) as u16;
    let sort_rect = Rect::new(
        area.right().saturating_sub(sort_width),
        area.y + 1,
        sort_width,
        1,
    );
    hits.agent_sort_toggle = if config.mouse_capture && agent_view_label.is_none() {
        sort_rect
    } else {
        Rect::default()
    };
    put_text(
        buffer,
        sort_rect.x,
        sort_rect.y,
        sort_rect.width,
        sort_label,
        Style::default()
            .fg(if agent_view_label.is_some() {
                config.palette.accent
            } else {
                config.palette.overlay0
            })
            .add_modifier(Modifier::BOLD),
    );
    true
}

pub(super) fn render_agent_list<T>(
    buffer: &mut Buffer,
    area: Rect,
    rows: &[T],
    empty_message: Option<&str>,
    config: &ClientShellConfig,
    agent_scroll: &mut usize,
    hits: &mut ShellHitMap,
    row_lines: impl Fn(&T) -> usize,
    mut render_row: impl FnMut(&mut Buffer, Rect, &T, &mut ShellHitMap),
) {
    let body = Rect::new(
        area.x,
        area.y.saturating_add(3),
        area.width,
        area.height.saturating_sub(3),
    );
    hits.agent_body = body;
    if body.is_empty() || rows.is_empty() {
        *agent_scroll = 0;
        if let Some(message) = empty_message.filter(|_| !body.is_empty()) {
            put_text(
                buffer,
                body.x,
                body.y,
                body.width,
                message,
                Style::default()
                    .fg(config.palette.overlay0)
                    .add_modifier(Modifier::DIM),
            );
        }
        return;
    }

    let row_heights = rows
        .iter()
        .map(|row| row_lines(row).max(1).min(u16::MAX as usize) as u16)
        .collect::<Vec<_>>();
    let gaps = rows
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if index + 1 < rows.len() {
                config.agents.row_gap
            } else {
                0
            }
        })
        .collect::<Vec<_>>();
    let metrics =
        super::scroll::list_scroll_metrics(&row_heights, &gaps, body.height, *agent_scroll);
    hits.agent_max_scroll = metrics.max_offset_from_bottom;
    hits.agent_scroll_metrics = Some(metrics);
    *agent_scroll = metrics
        .max_offset_from_bottom
        .saturating_sub(metrics.offset_from_bottom);
    let show_scrollbar = metrics.max_offset_from_bottom > 0 && body.width > 1;
    let content_width = body.width.saturating_sub(u16::from(show_scrollbar));
    let mut y = body.y;
    for (index, row) in rows.iter().enumerate().skip(*agent_scroll) {
        let height = row_heights[index].min(body.height);
        if y.saturating_add(height) > body.bottom() {
            break;
        }
        let rect = Rect::new(body.x, y, content_width, height);
        render_row(buffer, rect, row, hits);
        y = y
            .saturating_add(height)
            .saturating_add(if index + 1 < rows.len() {
                config.agents.row_gap
            } else {
                0
            });
    }

    if show_scrollbar {
        let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
        hits.agent_scrollbar = track;
        super::scroll::render_list_scrollbar(buffer, track, metrics, &config.palette);
    }
}

#[cfg(test)]
pub(super) fn agent_row(
    snapshot: &ClientShellSnapshot,
    pane_id: &str,
    config: &ClientShellConfig,
    machine: Option<&str>,
) -> Option<AgentRow> {
    agent_row_with_completion(snapshot, pane_id, config, machine, None, 0)
}

pub(super) fn agent_row_with_completion(
    snapshot: &ClientShellSnapshot,
    pane_id: &str,
    config: &ClientShellConfig,
    machine: Option<&str>,
    completed_at: Option<u64>,
    now_ms: u64,
) -> Option<AgentRow> {
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.pane_id == pane_id)?;
    let workspace = snapshot
        .workspaces
        .iter()
        .find(|workspace| workspace.workspace_id == agent.workspace_id)?;
    let tab = snapshot.tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
    let pane = snapshot
        .panes
        .iter()
        .find(|pane| pane.pane_id == agent.pane_id);
    let tab_count = snapshot
        .tabs
        .iter()
        .filter(|candidate| candidate.workspace_id == agent.workspace_id)
        .count();
    let tab_label = tab
        .filter(|tab| tab_count > 1 || tab.custom_label)
        .map(|tab| tab.label.as_str());
    let agent_label = agent
        .display_agent
        .as_deref()
        .or(agent.name.as_deref())
        .or(agent.agent.as_deref())
        .or(agent.title.as_deref());
    let labels = agent
        .state_labels
        .iter()
        .cloned()
        .collect::<HashMap<_, _>>();
    let tokens = agent.tokens.iter().cloned().collect::<HashMap<_, _>>();
    let state_text = labels
        .get(status_text(agent.agent_status))
        .map(String::as_str)
        .unwrap_or_else(|| sidebar_status_text(agent.agent_status));
    let age = completed_at.map(|time| now_ms.saturating_sub(time) / 1000);
    let completion_label = age.map(|seconds| completion_text(agent.agent_status, seconds));
    let state_text = completion_label.as_deref().unwrap_or(state_text);
    let canonical_agent = agent
        .agent
        .as_deref()
        .and_then(crate::detect::parse_agent_label);
    let mut rows = crate::ui::sidebar_agent_rows(
        &config.agents,
        crate::ui::AgentTokenContext {
            machine,
            workspace: &workspace.label,
            tab: tab_label,
            pane: agent
                .title
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| pane.and_then(|pane| pane.label.as_deref())),
            cwd: pane.and_then(|pane| {
                pane.foreground_cwd
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                    .or(pane.cwd.as_deref())
            }),
            agent_label,
            terminal_title: agent.terminal_title.as_deref(),
            terminal_title_stripped: agent.terminal_title_stripped.as_deref(),
            canonical_agent,
            tokens: &tokens,
        },
        state_text,
    );
    // The LLM summary is the card's headline, right under the title row.
    if let Some(summary) = tokens
        .get(SUMMARY_TOKEN)
        .map(|summary| summary.trim())
        .filter(|summary| !summary.is_empty())
    {
        let placed_by_layout = config
            .agents
            .rows_for_agent(canonical_agent)
            .iter()
            .flatten()
            .any(|token| token.is_custom(SUMMARY_TOKEN));
        if config.agents.cards.enabled && config.agents.cards.show_summary && !placed_by_layout {
            rows.insert(
                1.min(rows.len()),
                vec![crate::ui::ResolvedToken {
                    kind: crate::ui::ResolvedTokenKind::Custom(summary.to_owned()),
                    style: crate::config::SidebarTokenStyle {
                        bold: Some(true),
                        ..Default::default()
                    },
                }],
            );
        }
    }
    if completion_label.is_some()
        && !rows
            .iter()
            .flatten()
            .any(|token| matches!(token.kind, crate::ui::ResolvedTokenKind::StateText(_)))
    {
        rows.push(vec![crate::ui::ResolvedToken {
            kind: crate::ui::ResolvedTokenKind::StateText(state_text.to_owned()),
            style: Default::default(),
        }]);
    }
    Some(AgentRow {
        pane_id: agent.pane_id.clone(),
        status: agent.agent_status,
        focused: agent.focused,
        rows,
        recently_completed: age.is_some_and(|seconds| seconds < 300),
        completion_highlight: completed_at.is_some_and(|time| {
            now_ms.saturating_sub(time) < super::endpoint_agent_state::COMPLETION_HIGHLIGHT_MS
        }),
        flashing: completed_at
            .is_some_and(|time| now_ms.saturating_sub(time) < flash_window_ms(config)),
        flash_on: completed_at.is_some_and(|time| {
            let age = now_ms.saturating_sub(time);
            age < flash_window_ms(config) && (age / FLASH_PHASE_MS).is_multiple_of(2)
        }),
        stashed: false,
        hint: None,
    })
}

pub(super) fn flash_window_ms(config: &ClientShellConfig) -> u64 {
    u64::from(config.agents.cards.flash_seconds) * 1000
}

pub(super) fn render_agent_row(
    buffer: &mut Buffer,
    rect: Rect,
    row: &AgentRow,
    config: &ClientShellConfig,
) {
    if !config.agents.cards.enabled || rect.width < 8 {
        render_agent_lines(buffer, rect, row, config, None);
    } else if row.stashed {
        render_stashed_agent(buffer, rect, row, config);
    } else {
        render_agent_card(buffer, rect, row, config);
    }
}

fn card_background(row: &AgentRow, config: &ClientShellConfig) -> Option<ratatui::style::Color> {
    let palette = &config.palette;
    let lit = if row.flashing {
        row.flash_on
    } else {
        row.completion_highlight || row.awaiting_input()
    };
    if lit {
        Some(completion_background(palette))
    } else if row.focused {
        Some(palette.active_row_bg)
    } else {
        None
    }
}

fn render_agent_card(buffer: &mut Buffer, rect: Rect, row: &AgentRow, config: &ClientShellConfig) {
    let palette = &config.palette;
    let attention = row.needs_attention();
    let (top_left, top_right, bottom_left, bottom_right, horizontal, vertical) = if attention {
        ('┏', '┓', '┗', '┛', '━', '┃')
    } else {
        ('╭', '╮', '╰', '╯', '─', '│')
    };
    let mut border_style = Style::default().fg(if attention {
        status_color(row.status, palette)
    } else if row.focused {
        palette.accent
    } else {
        palette.surface_dim
    });
    if attention || row.focused {
        border_style = border_style.add_modifier(Modifier::BOLD);
    }
    if let Some(color) = card_background(row, config) {
        buffer.set_style(rect, Style::default().bg(color));
        border_style = border_style.bg(color);
    }
    let right = rect.right().saturating_sub(1);
    let bottom = rect.bottom().saturating_sub(1);
    let set = |buffer: &mut Buffer, x: u16, y: u16, character: char| {
        if let Some(cell) = buffer.cell_mut((x, y)) {
            cell.set_char(character).set_style(border_style);
        }
    };

    set(buffer, rect.x, rect.y, top_left);
    for x in rect.x + 1..right {
        set(buffer, x, rect.y, horizontal);
    }
    set(buffer, right, rect.y, top_right);
    for y in rect.y + 1..rect.bottom() {
        set(buffer, rect.x, y, vertical);
        set(buffer, right, y, vertical);
    }
    if rect.height >= 2 {
        set(buffer, rect.x, bottom, bottom_left);
        for x in rect.x + 1..right {
            set(buffer, x, bottom, horizontal);
        }
        set(buffer, right, bottom, bottom_right);
    }

    // The number hint sits in the top border's right corner.
    let mut title_limit = rect.width.saturating_sub(4);
    if let Some(hint) = row.hint {
        let label = format!(" {hint} ");
        let width = label.len() as u16;
        if rect.width > width + 8 {
            put_text(
                buffer,
                right.saturating_sub(width),
                rect.y,
                width,
                &label,
                border_style,
            );
            title_limit = title_limit.saturating_sub(width + 1);
        }
    }

    // The first token row is the card title inside the top border; the rest
    // fill the body. The last line is reserved for the bottom border.
    let content_rows = rect.height.saturating_sub(1).max(1);
    let inner = Rect::new(
        rect.x + 1,
        rect.y,
        rect.width.saturating_sub(2),
        content_rows,
    );
    render_agent_lines(buffer, inner, row, config, Some(title_limit));
}

fn render_stashed_agent(
    buffer: &mut Buffer,
    rect: Rect,
    row: &AgentRow,
    config: &ClientShellConfig,
) {
    let line = Rect::new(rect.x, rect.y, rect.width, rect.height.min(1));
    render_agent_lines(buffer, line, row, config, None);
    put_text(
        buffer,
        line.x,
        line.y,
        1,
        "z",
        Style::default().fg(config.palette.overlay0),
    );
    buffer.set_style(
        line,
        Style::default()
            .fg(config.palette.overlay0)
            .add_modifier(Modifier::DIM),
    );
}

/// Draw the configured token rows. With `title_limit`, the first row is drawn
/// over a card's top border: only its own text cells are painted so the
/// border stays visible around it.
fn render_agent_lines(
    buffer: &mut Buffer,
    rect: Rect,
    row: &AgentRow,
    config: &ClientShellConfig,
    title_limit: Option<u16>,
) {
    let palette = &config.palette;
    let row_style = if title_limit.is_some() {
        Style::default()
    } else if row.completion_highlight || row.awaiting_input() {
        Style::default().bg(completion_background(palette))
    } else if row.focused {
        Style::default().bg(palette.active_row_bg)
    } else {
        Style::default()
    };
    let name_style = if row.focused {
        Style::default()
            .fg(palette.text)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(palette.subtext0)
            .add_modifier(Modifier::BOLD)
    };
    let status_style = Style::default().fg(status_color(row.status, palette));
    let status_style = if row.recently_completed {
        status_style.add_modifier(Modifier::BOLD)
    } else {
        status_style
    };
    let secondary = Style::default().fg(palette.overlay0);
    let icon = (
        status_icon(row.status, config.status_indicators),
        Style::default().fg(status_color(row.status, palette)),
    );
    let rows = if row.rows.is_empty() {
        vec![vec![crate::ui::ResolvedToken {
            kind: crate::ui::ResolvedTokenKind::StateIcon,
            style: Default::default(),
        }]]
    } else {
        row.rows.clone()
    };
    for (index, tokens) in rows.iter().take(rect.height as usize).enumerate() {
        let indent = match (index, title_limit) {
            (0, _) => 1,
            (_, Some(_)) => 2,
            _ => 3,
        };
        let width = match (index, title_limit) {
            (0, Some(limit)) => limit,
            _ => rect.width.saturating_sub(indent as u16),
        };
        let mut spans = vec![ratatui::text::Span::raw(" ".repeat(indent))];
        spans.extend(crate::ui::resolved_token_spans(
            tokens,
            icon,
            status_style,
            name_style,
            secondary,
            secondary,
            palette,
            width as usize,
        ));
        let over_border = index == 0 && title_limit.is_some();
        if over_border {
            // One space separates the title from the border that follows it.
            spans.push(ratatui::text::Span::raw(" "));
        }
        let line = Line::from(spans);
        let line_width = if over_border {
            // Paint only the title's own cells so the border stays visible.
            (line.width() as u16).min(rect.width)
        } else {
            rect.width
        };
        Paragraph::new(line).style(row_style).render(
            Rect::new(rect.x, rect.y + index as u16, line_width, 1),
            buffer,
        );
    }
}

fn completion_background(palette: &crate::app::state::Palette) -> ratatui::style::Color {
    use ratatui::style::Color;
    match (palette.panel_bg, palette.red) {
        (Color::Rgb(r, g, b), Color::Rgb(red, green, blue)) => Color::Rgb(
            ((u16::from(r) * 3 + u16::from(red)) / 4) as u8,
            ((u16::from(g) * 3 + u16::from(green)) / 4) as u8,
            ((u16::from(b) * 3 + u16::from(blue)) / 4) as u8,
        ),
        _ => palette.red,
    }
}

fn put_text(buffer: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    for (offset, character) in text.chars().take(width as usize).enumerate() {
        if let Some(cell) = buffer.cell_mut((x + offset as u16, y)) {
            cell.set_char(character).set_style(style);
        }
    }
}

fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

fn sidebar_status_text(status: crate::api::schema::AgentStatus) -> &'static str {
    use crate::api::schema::AgentStatus;
    match status {
        AgentStatus::Blocked => "blocked",
        AgentStatus::Done => "done",
        AgentStatus::Working => "working",
        AgentStatus::Idle | AgentStatus::Unknown => "idle",
    }
}

pub(super) fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn completion_text(status: crate::api::schema::AgentStatus, age_seconds: u64) -> String {
    let age = match age_seconds {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", age_seconds / 60),
        3600..86400 => format!("{}h ago", age_seconds / 3600),
        _ => format!("{}d ago", age_seconds / 86400),
    };
    if status == crate::api::schema::AgentStatus::Done {
        format!("done · {age}")
    } else if status == crate::api::schema::AgentStatus::Blocked {
        format!("asked {age}")
    } else {
        format!("finished {age}")
    }
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    #[test]
    fn completion_background_overrides_focus_for_ten_seconds() {
        let config = ClientShellConfig::from_config(&crate::config::Config::default());
        let mut snapshot = super::super::tests::snapshot();
        snapshot.agents = vec![crate::protocol::ClientShellAgent {
            pane_id: "pane".into(),
            workspace_id: "ws_1".into(),
            tab_id: "tab_1".into(),
            name: None,
            display_agent: None,
            agent: Some("codex".into()),
            title: None,
            terminal_title: None,
            terminal_title_stripped: None,
            agent_status: crate::api::schema::AgentStatus::Idle,
            state_change_seq: 1,
            state_labels: Vec::new(),
            tokens: Vec::new(),
            focused: true,
        }];
        for focused in [false, true] {
            snapshot.agents[0].focused = focused;
            for (now, highlighted) in [(100_000, true), (109_999, true), (110_000, false)] {
                let row =
                    agent_row_with_completion(&snapshot, "pane", &config, None, Some(100_000), now)
                        .unwrap();
                assert_eq!(row.completion_highlight, highlighted);
                let area = Rect::new(0, 0, 40, row.rows.len() as u16);
                let mut buffer = Buffer::empty(area);
                render_agent_row(&mut buffer, area, &row, &config);
                let expected = if highlighted {
                    completion_background(&config.palette)
                } else if focused {
                    config.palette.active_row_bg
                } else {
                    ratatui::style::Color::Reset
                };
                assert_eq!(buffer[(39, 0)].bg, expected);
            }
        }
    }

    #[test]
    fn blocked_agents_keep_the_highlight_until_answered() {
        use crate::api::schema::AgentStatus;
        let palette = ClientShellConfig::from_config(&crate::config::Config::default()).palette;
        let mut snapshot = super::super::tests::snapshot();
        snapshot.agents = vec![crate::protocol::ClientShellAgent {
            pane_id: "pane".into(),
            workspace_id: "ws_1".into(),
            tab_id: "tab_1".into(),
            name: None,
            display_agent: None,
            agent: Some("codex".into()),
            title: None,
            terminal_title: None,
            terminal_title_stripped: None,
            agent_status: AgentStatus::Blocked,
            state_change_seq: 1,
            state_labels: Vec::new(),
            tokens: Vec::new(),
            focused: true,
        }];
        let highlight = completion_background(&palette);
        for (cards, stashed) in [(true, false), (false, false), (true, true)] {
            let mut config = ClientShellConfig::from_config(&crate::config::Config::default());
            config.agents.cards.enabled = cards;
            let mut row =
                agent_row_with_completion(&snapshot, "pane", &config, None, None, 1_000_000)
                    .unwrap();
            row.stashed = stashed;
            let area = Rect::new(0, 0, 40, agent_row_height(&row, &config) as u16);
            let mut buffer = Buffer::empty(area);
            render_agent_row(&mut buffer, area, &row, &config);
            if stashed {
                assert_ne!(buffer[(20, 0)].bg, highlight);
            } else {
                assert_eq!(buffer[(20, 0)].bg, highlight, "cards={cards}");
            }
        }
    }

    #[test]
    fn completion_age_formats_boundaries() {
        use crate::api::schema::AgentStatus;
        assert_eq!(completion_text(AgentStatus::Done, 0), "done · just now");
        assert_eq!(completion_text(AgentStatus::Idle, 120), "finished 2m ago");
        assert_eq!(completion_text(AgentStatus::Idle, 3600), "finished 1h ago");
        assert_eq!(completion_text(AgentStatus::Idle, 86400), "finished 1d ago");
    }
}
