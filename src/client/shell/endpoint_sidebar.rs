use super::render::{display_width, put_right_text, put_text, ShellRenderState};
use super::*;

fn collapsed_groups_for_endpoint<'a>(
    state: &'a ShellRenderState<'_>,
    endpoint_id: &ClientEndpointId,
) -> Option<&'a HashSet<String>> {
    if endpoint_id.is_local() {
        Some(state.collapsed_groups)
    } else {
        state.remote_collapsed_groups.get(endpoint_id)
    }
}

pub(super) fn render_collapsed(
    buffer: &mut Buffer,
    area: Rect,
    config: &ClientShellConfig,
    state: &mut ShellRenderState<'_>,
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    super::render::render_sidebar_background(buffer, area, palette);
    let (workspace_area, divider_y, detail_area) = super::sidebar::collapsed_sidebar_sections(area);
    let mut total_rows = 0usize;
    let mut selected_row = None;
    let reveal = std::mem::take(state.reveal_navigation_workspace);
    for endpoint in state.endpoints {
        total_rows += 1;
        if state.collapsed_endpoints.contains(&endpoint.endpoint_id) {
            continue;
        }
        if let Some(snapshot) = endpoint.snapshot.as_deref() {
            if reveal {
                if let Some(target) = state
                    .selected_workspace_id
                    .filter(|target| target.endpoint_id == endpoint.endpoint_id)
                {
                    selected_row = snapshot
                        .workspaces
                        .iter()
                        .position(|workspace| workspace.workspace_id == target.workspace_id)
                        .map(|index| total_rows + index);
                }
            }
            total_rows += snapshot.workspaces.len();
        }
    }
    let height = usize::from(workspace_area.height);
    let max_scroll = total_rows.saturating_sub(height);
    *state.workspace_scroll = (*state.workspace_scroll).min(max_scroll);
    if let Some(row) = selected_row {
        if row < *state.workspace_scroll {
            *state.workspace_scroll = row;
        } else if row >= state.workspace_scroll.saturating_add(height) {
            *state.workspace_scroll = row.saturating_add(1).saturating_sub(height).min(max_scroll);
        }
    }
    hits.workspace_max_scroll = max_scroll;
    let mut skip = *state.workspace_scroll;
    let mut y = workspace_area.y;
    for (index, endpoint) in state.endpoints.iter().enumerate() {
        if y >= workspace_area.bottom() {
            break;
        }
        let rect = Rect::new(workspace_area.x, y, workspace_area.width, 1);
        let active = &endpoint.endpoint_id == state.active_endpoint_id;
        let collapsed = state.collapsed_endpoints.contains(&endpoint.endpoint_id);
        if skip > 0 {
            skip -= 1;
        } else {
            if active && collapsed {
                buffer.set_style(rect, Style::default().bg(palette.active_row_bg));
            }
            let label = if endpoint.endpoint_id.is_local() {
                "L".to_owned()
            } else {
                (index + 1).to_string()
            };
            let marker = if collapsed { "▸" } else { "▾" };
            put_text(
                buffer,
                rect.x,
                rect.y,
                rect.width.saturating_sub(1),
                &format!("{marker}{label}"),
                Style::default().fg(if endpoint.status == ClientEndpointStatus::Online {
                    palette.text
                } else {
                    palette.overlay0
                }),
            );
            let mut status_badge = Rect::default();
            if !endpoint.endpoint_id.is_local() {
                let (glyph, _, color) = endpoint_status_presentation(endpoint.status, palette);
                let width = display_width(glyph).min(rect.width);
                status_badge = Rect::new(rect.right().saturating_sub(width), rect.y, width, 1);
                put_right_text(
                    buffer,
                    rect,
                    rect.y,
                    glyph,
                    state.machine_diagnostics.badge_style(
                        endpoint,
                        palette,
                        Style::default().fg(color),
                    ),
                );
            }
            hits.machines.push(MachineHit {
                rect,
                status_badge,
                collapse_toggle: Rect::new(rect.x, rect.y, u16::from(rect.width > 1), 1),
                endpoint_id: endpoint.endpoint_id.clone(),
            });
            y = y.saturating_add(1);
        }
        if collapsed {
            continue;
        }
        let Some(snapshot) = endpoint.snapshot.as_deref() else {
            continue;
        };
        for workspace in &snapshot.workspaces {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if y >= workspace_area.bottom() {
                break;
            }
            let rect = Rect::new(workspace_area.x, y, workspace_area.width, 1);
            let focused = active && workspace.focused;
            let selected = state.selected_workspace_id.is_some_and(|target| {
                target.matches(&endpoint.endpoint_id, &workspace.workspace_id)
            });
            let selection_background = if palette.selection_bg == ratatui::style::Color::Reset {
                palette.active_row_bg
            } else {
                palette.selection_bg
            };
            if selected {
                buffer.set_style(rect, Style::default().bg(selection_background));
            } else if focused {
                buffer.set_style(
                    rect,
                    Style::default().bg(super::sidebar::workspace_active_background(
                        palette,
                        state.selected_workspace_id.is_some(),
                    )),
                );
            }
            let stale = endpoint.status != ClientEndpointStatus::Online;
            let number = format!(" {}", workspace.number);
            let number_width = super::render::display_width(&number).min(rect.width);
            let dim = if stale {
                Modifier::DIM
            } else {
                Modifier::empty()
            };
            put_text(
                buffer,
                rect.x,
                rect.y,
                number_width,
                &number,
                Style::default()
                    .fg(if focused && !stale {
                        palette.text
                    } else {
                        palette.overlay0
                    })
                    .add_modifier(dim),
            );
            put_text(
                buffer,
                rect.x.saturating_add(number_width),
                rect.y,
                rect.width.saturating_sub(number_width),
                status_icon(workspace.agent_status, config.status_indicators),
                Style::default()
                    .fg(if stale {
                        palette.overlay0
                    } else {
                        status_color(workspace.agent_status, palette)
                    })
                    .add_modifier(dim),
            );
            hits.workspaces.push(WorkspaceHit {
                rect,
                endpoint_id: endpoint.endpoint_id.clone(),
                workspace_id: workspace.workspace_id.clone(),
                indented: false,
                group_toggle: None,
            });
            y = y.saturating_add(1);
        }
    }
    if let Some(divider_y) = divider_y {
        put_text(
            buffer,
            workspace_area.x,
            divider_y,
            workspace_area.width,
            &"─".repeat(workspace_area.width as usize),
            Style::default().fg(palette.surface_dim),
        );
    }
    super::endpoint_agents::render_collapsed(
        buffer,
        detail_area,
        state.endpoints,
        state.active_endpoint_id,
        config,
        hits,
    );
    hits.sidebar_toggle = if area.is_empty() || workspace_area.width == 0 {
        Rect::default()
    } else {
        Rect::new(
            workspace_area.x + workspace_area.width / 2,
            area.bottom().saturating_sub(1),
            1,
            1,
        )
    };
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "»",
        Style::default().fg(palette.overlay0),
    );
}

pub(super) fn render_expanded(
    buffer: &mut Buffer,
    area: Rect,
    active_snapshot: Option<&ClientShellSnapshot>,
    config: &ClientShellConfig,
    state: &mut ShellRenderState<'_>,
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    super::render::render_sidebar_background(buffer, area, palette);
    hits.sidebar_divider = if area.is_empty() {
        Rect::default()
    } else {
        Rect::new(area.right().saturating_sub(1), area.y, 1, area.height)
    };
    let empty_collapsed_groups = HashSet::new();

    enum Row {
        Endpoint(usize),
        Workspace {
            endpoint: usize,
            entry: WorkspaceEntry,
        },
    }
    let mut rows = Vec::new();
    for (endpoint_index, endpoint) in state.endpoints.iter().enumerate() {
        rows.push(Row::Endpoint(endpoint_index));
        if state.collapsed_endpoints.contains(&endpoint.endpoint_id) {
            continue;
        }
        if let Some(snapshot) = endpoint.snapshot.as_deref() {
            let collapsed_groups = collapsed_groups_for_endpoint(state, &endpoint.endpoint_id)
                .unwrap_or(&empty_collapsed_groups);
            rows.extend(
                super::sidebar::workspace_entries(snapshot, collapsed_groups)
                    .into_iter()
                    .map(|entry| Row::Workspace {
                        endpoint: endpoint_index,
                        entry,
                    }),
            );
        }
    }
    let row_heights = rows
        .iter()
        .map(|row| match row {
            Row::Endpoint(_) => 1,
            Row::Workspace { endpoint, entry } => {
                let endpoint = &state.endpoints[*endpoint];
                let collapsed_groups = collapsed_groups_for_endpoint(state, &endpoint.endpoint_id)
                    .unwrap_or(&empty_collapsed_groups);
                endpoint
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| {
                        let workspace = snapshot.workspaces.get(entry.index)?;
                        Some(
                            super::sidebar::workspace_rows(
                                workspace,
                                super::sidebar::displayed_workspace_status(
                                    snapshot,
                                    workspace,
                                    collapsed_groups,
                                ),
                                entry.indented,
                                &config.spaces,
                            )
                            .len()
                            .max(1)
                            .min(u16::MAX as usize) as u16,
                        )
                    })
                    .unwrap_or(1)
            }
        })
        .collect::<Vec<_>>();
    let gaps = rows
        .iter()
        .enumerate()
        .map(|(index, row)| match (row, rows.get(index + 1)) {
            (
                Row::Workspace { endpoint, .. },
                Some(Row::Workspace {
                    endpoint: next_endpoint,
                    entry,
                }),
            ) if endpoint == next_endpoint => u16::from(!entry.indented) * config.spaces.row_gap,
            _ => 0,
        })
        .collect::<Vec<_>>();

    // The machine tree never takes more room than its rows need; the split
    // is only its upper bound, so a lone local machine leaves the agents panel
    // most of the sidebar.
    let gauge_rows = if state.host_stats.is_some() {
        HOST_STATS_ROWS
    } else {
        0
    };
    let list_rows = row_heights
        .iter()
        .chain(&gaps)
        .map(|h| usize::from(*h))
        .sum::<usize>();
    let content_rows = list_rows + usize::from(gauge_rows);
    let split = fitted_section_split(area, state.sidebar_section_split, content_rows);
    let (workspace_area, detail_area) = crate::ui::expanded_sidebar_sections(area, split);
    hits.sidebar_section_divider = crate::ui::sidebar_section_divider_rect(area, split);
    put_text(
        buffer,
        workspace_area.x,
        workspace_area.y,
        workspace_area.width,
        " machines",
        Style::default()
            .fg(palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );
    // This computer's CPU and memory, under the header.
    let gauge_rows = fitted_host_stats_rows(workspace_area.height, list_rows);
    let gauge_rows = match state.host_stats {
        Some(stats) if gauge_rows > 0 => {
            render_host_stats(
                buffer,
                Rect::new(
                    workspace_area.x,
                    workspace_area.y.saturating_add(1),
                    workspace_area.width,
                    gauge_rows,
                ),
                stats,
                palette,
            );
            gauge_rows
        }
        _ => 0,
    };
    let body = Rect::new(
        workspace_area.x,
        workspace_area
            .y
            .saturating_add(WORKSPACE_HEADER_ROWS + gauge_rows),
        workspace_area.width,
        workspace_area
            .height
            .saturating_sub(WORKSPACE_HEADER_ROWS + gauge_rows + 1),
    );
    hits.workspace_body = body;
    let reveal_navigation = !body.is_empty() && std::mem::take(state.reveal_navigation_workspace);
    let reveal_focus = !body.is_empty() && std::mem::take(state.reveal_focused_workspace);
    if reveal_navigation || reveal_focus {
        let selected_row = rows.iter().position(|row| match row {
            Row::Workspace { endpoint, entry } => {
                let endpoint = &state.endpoints[*endpoint];
                endpoint
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| snapshot.workspaces.get(entry.index))
                    .is_some_and(|workspace| {
                        if reveal_navigation {
                            state.selected_workspace_id.is_some_and(|target| {
                                target.matches(&endpoint.endpoint_id, &workspace.workspace_id)
                            })
                        } else {
                            &endpoint.endpoint_id == state.active_endpoint_id
                                && active_snapshot.is_some_and(|snapshot| {
                                    snapshot.focused_workspace_id.as_deref()
                                        == Some(workspace.workspace_id.as_str())
                                })
                        }
                    })
            }
            Row::Endpoint(_) => false,
        });
        if let Some(selected_row) = selected_row {
            *state.workspace_scroll = super::scroll::list_scroll_start_to_reveal(
                &row_heights,
                &gaps,
                body.height,
                *state.workspace_scroll,
                selected_row,
            );
        }
    }
    let metrics = super::scroll::list_scroll_metrics(
        &row_heights,
        &gaps,
        body.height,
        *state.workspace_scroll,
    );
    hits.workspace_max_scroll = metrics.max_offset_from_bottom;
    hits.workspace_scroll_metrics = Some(metrics);
    *state.workspace_scroll = metrics
        .max_offset_from_bottom
        .saturating_sub(metrics.offset_from_bottom);
    let show_scrollbar = metrics.max_offset_from_bottom > 0 && body.width > 1;
    let content_width = body.width.saturating_sub(u16::from(show_scrollbar));
    let mut y = body.y;
    for (row_index, row) in rows.iter().enumerate().skip(*state.workspace_scroll) {
        match row {
            Row::Endpoint(index) => {
                if y >= body.bottom() {
                    break;
                }
                let endpoint = &state.endpoints[*index];
                let rect = Rect::new(body.x, y, content_width, 1);
                let collapsed = state.collapsed_endpoints.contains(&endpoint.endpoint_id);
                let marker = if collapsed { "▸" } else { "▾" };
                let status_badge = render_endpoint_row(
                    buffer,
                    rect,
                    marker,
                    endpoint,
                    collapsed && &endpoint.endpoint_id == state.active_endpoint_id,
                    state.machine_diagnostics,
                    palette,
                );
                hits.machines.push(MachineHit {
                    rect,
                    status_badge,
                    collapse_toggle: Rect::new(
                        rect.x.saturating_add(1),
                        rect.y,
                        u16::from(rect.width > 1),
                        1,
                    ),
                    endpoint_id: endpoint.endpoint_id.clone(),
                });
                y = y
                    .saturating_add(1)
                    .saturating_add(gaps.get(row_index).copied().unwrap_or(0));
            }
            Row::Workspace { endpoint, entry } => {
                let endpoint = &state.endpoints[*endpoint];
                let Some(snapshot) = endpoint.snapshot.as_deref() else {
                    continue;
                };
                let Some(workspace) = snapshot.workspaces.get(entry.index) else {
                    continue;
                };
                let collapsed_groups = collapsed_groups_for_endpoint(state, &endpoint.endpoint_id)
                    .unwrap_or(&empty_collapsed_groups);
                let status = super::sidebar::displayed_workspace_status(
                    snapshot,
                    workspace,
                    collapsed_groups,
                );
                let tokens = super::sidebar::workspace_rows(
                    workspace,
                    status,
                    entry.indented,
                    &config.spaces,
                );
                let height = (tokens.len().max(1).min(u16::MAX as usize) as u16).min(body.height);
                if y.saturating_add(height) > body.bottom() {
                    break;
                }
                let rect = Rect::new(body.x, y, content_width, height);
                let nested = Rect::new(
                    rect.x.saturating_add(2),
                    rect.y,
                    rect.width.saturating_sub(2),
                    rect.height,
                );
                let endpoint_active = &endpoint.endpoint_id == state.active_endpoint_id;
                let selected = state.selected_workspace_id.is_some_and(|target| {
                    target.matches(&endpoint.endpoint_id, &workspace.workspace_id)
                });
                super::sidebar::render_workspace_rows(
                    buffer,
                    nested,
                    status,
                    config.status_indicators,
                    entry,
                    tokens,
                    endpoint_active && workspace.focused,
                    selected,
                    state.selected_workspace_id.is_some(),
                    false,
                    palette,
                );
                if endpoint.status != ClientEndpointStatus::Online {
                    buffer.set_style(
                        rect,
                        Style::default()
                            .fg(palette.overlay0)
                            .add_modifier(Modifier::DIM),
                    );
                }
                let group_toggle = super::sidebar::render_parent_group_toggle(
                    buffer,
                    rect,
                    snapshot,
                    entry.index,
                    collapsed_groups,
                    palette,
                );
                hits.workspaces.push(WorkspaceHit {
                    rect,
                    endpoint_id: endpoint.endpoint_id.clone(),
                    workspace_id: workspace.workspace_id.clone(),
                    indented: entry.indented,
                    group_toggle,
                });
                y = y
                    .saturating_add(height)
                    .saturating_add(gaps.get(row_index).copied().unwrap_or(0));
            }
        }
    }
    if show_scrollbar {
        let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
        hits.workspace_scrollbar = track;
        super::scroll::render_list_scrollbar(buffer, track, metrics, palette);
    }

    let footer_y = workspace_area.bottom().saturating_sub(1);
    if config.mouse_capture {
        let label = format!(" new · {}", active_endpoint_label(state));
        hits.new_workspace = Rect::new(
            workspace_area.x,
            footer_y,
            display_width(&label).min(workspace_area.width),
            u16::from(workspace_area.height > 0),
        );
        put_text(
            buffer,
            workspace_area.x,
            footer_y,
            workspace_area.width,
            &label,
            Style::default().fg(palette.overlay0),
        );
        let attention = active_snapshot.is_some_and(super::global_menu::global_menu_attention);
        let width = if attention { 8 } else { 6 }.min(workspace_area.width);
        hits.global_launcher = Rect::new(
            workspace_area.right().saturating_sub(width),
            footer_y,
            width,
            1,
        );
        put_right_text(
            buffer,
            workspace_area,
            footer_y,
            if attention { "● menu" } else { "menu" },
            Style::default().fg(if attention {
                palette.accent
            } else {
                palette.overlay0
            }),
        );
    }
    super::endpoint_agents::render_expanded(
        buffer,
        detail_area,
        active_snapshot.and_then(|snapshot| snapshot.agent_view_label.as_deref()),
        state.endpoints,
        state.active_endpoint_id,
        config,
        state.agent_scroll,
        hits,
    );
    hits.sidebar_toggle = Rect::new(
        area.right().saturating_sub(2),
        area.bottom().saturating_sub(1),
        u16::from(area.width > 1),
        u16::from(area.height > 0),
    );
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "«",
        Style::default().fg(palette.overlay0),
    );
}

fn active_endpoint_label<'a>(state: &'a ShellRenderState<'_>) -> &'a str {
    state
        .endpoints
        .iter()
        .find(|endpoint| &endpoint.endpoint_id == state.active_endpoint_id)
        .map_or("Local", |endpoint| endpoint.label.as_str())
}

fn render_endpoint_row(
    buffer: &mut Buffer,
    rect: Rect,
    marker: &str,
    endpoint: &ClientShellEndpoint,
    highlighted: bool,
    auth: &super::machine_diagnostics::MachineDiagnostics,
    palette: &Palette,
) -> Rect {
    if highlighted {
        buffer.set_style(rect, Style::default().bg(palette.active_row_bg));
    }
    let (glyph, state, color) = endpoint_status_presentation(endpoint.status, palette);
    let state = if endpoint.status == ClientEndpointStatus::Online {
        ""
    } else {
        state
    };
    let signal = if auth.required_for(endpoint) {
        "! auth".to_owned()
    } else if endpoint.status == ClientEndpointStatus::Attention {
        "! error".to_owned()
    } else if endpoint.endpoint_id.is_local() {
        String::new()
    } else if state.is_empty() {
        glyph.to_owned()
    } else {
        format!("{glyph} {state}")
    };
    let signal_width = display_width(&signal).min(rect.width);
    put_text(
        buffer,
        rect.x,
        rect.y,
        rect.width.saturating_sub(signal_width.saturating_add(1)),
        &format!(" {marker} {}", endpoint.label),
        Style::default()
            .fg(
                if matches!(endpoint.status, ClientEndpointStatus::Disabled) {
                    palette.overlay0
                } else {
                    palette.text
                },
            )
            .add_modifier(Modifier::BOLD),
    );
    put_right_text(
        buffer,
        rect,
        rect.y,
        &signal,
        auth.badge_style(endpoint, palette, Style::default().fg(color)),
    );
    Rect::new(
        rect.right().saturating_sub(signal_width),
        rect.y,
        signal_width,
        1,
    )
}

/// Section split that shrinks the machine tree to fit `content_rows`, using
/// `split` as the most it may take.
pub(super) fn fitted_section_split(area: Rect, split: f32, content_rows: usize) -> f32 {
    let height = area.height;
    if height < 6 {
        return split;
    }
    // Header rows above the list, one free row to drop a dragged workspace
    // after the last one, and the footer row.
    let needed = content_rows + usize::from(WORKSPACE_HEADER_ROWS) + 2;
    let fitted = needed as f32 / f32::from(height);
    split.min(fitted)
}

const TOP_PROCESSES: usize = crate::host_stats::TOP_PROCESSES;

/// Lines the memory history graph takes.
const HISTORY_ROWS: u16 = 2;

/// Lines the CPU/memory gauge takes in the machines section: the gauge line,
/// one line per top process by CPU and by memory, and the memory history.
pub(super) const HOST_STATS_ROWS: u16 = 1 + 2 * TOP_PROCESSES as u16 + HISTORY_ROWS;

/// List rows the per-process lines must leave visible, when the list has them.
const HOST_STATS_MIN_LIST_ROWS: usize = 8;

/// Gauge rows that fit above a list of `list_rows`: the graph gives way first,
/// then the whole gauge.
pub(super) fn host_stats_rows(section_height: u16, list_rows: usize) -> u16 {
    let available = section_height.saturating_sub(WORKSPACE_HEADER_ROWS + 1);
    let wanted = list_rows.clamp(2, HOST_STATS_MIN_LIST_ROWS);
    [HOST_STATS_ROWS, HOST_STATS_ROWS - HISTORY_ROWS]
        .into_iter()
        .find(|rows| usize::from(available.saturating_sub(*rows)) >= wanted)
        .unwrap_or(0)
}

/// Like `host_stats_rows`, but keeps the gauge line alone while it fits.
fn fitted_host_stats_rows(section_height: u16, list_rows: usize) -> u16 {
    match host_stats_rows(section_height, list_rows) {
        0 => u16::from(section_height > WORKSPACE_HEADER_ROWS + 3),
        rows => rows,
    }
}

/// `cpu 23% ███░░  mem 18.2/31.9G ███░░`, the top three processes by CPU and
/// by memory, one per line, and a graph of memory used over time.
pub(super) fn render_host_stats(
    buffer: &mut Buffer,
    area: Rect,
    stats: &crate::host_stats::HostStats,
    palette: &crate::app::state::Palette,
) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let label = Style::default().fg(palette.overlay0);
    let value = Style::default().fg(palette.subtext0);
    let memory_percent = if stats.memory_total == 0 {
        0.0
    } else {
        stats.memory_used as f32 * 100.0 / stats.memory_total as f32
    };
    let cpu_text = format!("{:>3.0}%", stats.cpu_percent.clamp(0.0, 100.0));
    let memory_text = format!(
        "{}/{}",
        format_bytes(stats.memory_used),
        format_bytes(stats.memory_total)
    );
    // " cpu " + value + " " + bar + "  mem " + value + " " + bar
    let fixed = 5 + display_width(&cpu_text) + 1 + 6 + display_width(&memory_text) + 1;
    let bar_width = (area.width.saturating_sub(fixed) / 2).clamp(2, 12);
    let mut x = area.x;
    let put = |buffer: &mut Buffer, x: &mut u16, text: &str, style: Style| {
        let width = area.right().saturating_sub(*x);
        put_text(buffer, *x, area.y, width, text, style);
        *x = x.saturating_add(display_width(text));
    };
    put(buffer, &mut x, " cpu ", label);
    put(buffer, &mut x, &cpu_text, value);
    put(buffer, &mut x, " ", label);
    render_gauge_bar(buffer, &mut x, area, bar_width, stats.cpu_percent, palette);
    put(buffer, &mut x, "  mem ", label);
    put(buffer, &mut x, &memory_text, value);
    put(buffer, &mut x, " ", label);
    render_gauge_bar(buffer, &mut x, area, bar_width, memory_percent, palette);

    // One process per line: the list label on its first line, the name on the
    // left and the figure right-aligned.
    let lists = [
        (
            " cpu: ",
            stats
                .top_cpu
                .iter()
                .map(|process| {
                    (
                        process.name.as_str(),
                        format!("{:.0}%", process.cpu_percent),
                    )
                })
                .collect::<Vec<_>>(),
        ),
        (
            " mem: ",
            stats
                .top_memory
                .iter()
                .map(|process| (process.name.as_str(), format_bytes(process.memory_bytes)))
                .collect::<Vec<_>>(),
        ),
    ];
    let mut y = area.y.saturating_add(1);
    for (prefix, entries) in lists {
        for (index, (name, figure)) in entries.iter().take(TOP_PROCESSES).enumerate() {
            if y >= area.bottom() {
                return;
            }
            if index == 0 {
                put_text(buffer, area.x, y, area.width, prefix, label);
            }
            let start = area.x.saturating_add(display_width(prefix));
            let figure_width = display_width(figure);
            let figure_x = area.right().saturating_sub(figure_width + 1).max(start);
            let name_width = figure_x.saturating_sub(start).saturating_sub(1);
            put_text(buffer, start, y, name_width, name, value);
            put_text(
                buffer,
                figure_x,
                y,
                area.right().saturating_sub(figure_x),
                figure,
                value,
            );
            y = y.saturating_add(1);
        }
    }
    if y.saturating_add(HISTORY_ROWS) <= area.bottom() {
        render_memory_history(
            buffer,
            Rect::new(area.x, y, area.width, HISTORY_ROWS),
            stats,
            palette,
        );
    }
}

/// A line of memory used over time, newest on the right, with the top and
/// bottom of its scale on the left.
fn render_memory_history(
    buffer: &mut Buffer,
    area: Rect,
    stats: &crate::host_stats::HostStats,
    palette: &crate::app::state::Palette,
) {
    use ratatui::widgets::{Axis, Chart, Dataset, GraphType, Widget};

    const SCALE_WIDTH: u16 = 8;
    let plot = Rect::new(
        area.x.saturating_add(SCALE_WIDTH),
        area.y,
        area.width.saturating_sub(SCALE_WIDTH + 1),
        area.height,
    );
    // Braille cells are two dots wide: one point per dot.
    let dots = usize::from(plot.width) * 2;
    let history = &stats.memory_history;
    let shown = &history[history.len().saturating_sub(dots)..];
    let (Some(&min), Some(&max)) = (shown.iter().min(), shown.iter().max()) else {
        return;
    };
    // At least a tenth of the machine's memory, so noise stays flat.
    let span = (max - min).max(stats.memory_total / 10).max(1);
    let low = min.saturating_sub((span - (max - min)) / 2);
    let high = low + span;

    let label = Style::default().fg(palette.overlay0);
    for (y, bytes) in [(area.y, high), (area.bottom() - 1, low)] {
        let text = format!("{:>7}", format_bytes(bytes));
        put_text(buffer, area.x, y, SCALE_WIDTH, &text, label);
    }
    let points = shown
        .iter()
        .rev()
        .enumerate()
        .map(|(age, used)| (-(age as f64), *used as f64))
        .collect::<Vec<_>>();
    let line = Dataset::default()
        .marker(ratatui::symbols::Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::default().fg(palette.green))
        .data(&points);
    Chart::new(vec![line])
        .x_axis(Axis::default().bounds([1.0 - dots as f64, 0.0]))
        .y_axis(Axis::default().bounds([low as f64, high as f64]))
        .render(plot, buffer);
}

fn render_gauge_bar(
    buffer: &mut Buffer,
    x: &mut u16,
    area: Rect,
    width: u16,
    percent: f32,
    palette: &crate::app::state::Palette,
) {
    let percent = percent.clamp(0.0, 100.0);
    let filled = ((percent / 100.0) * f32::from(width)).round() as u16;
    let color = if percent >= 85.0 {
        palette.red
    } else if percent >= 60.0 {
        palette.yellow
    } else {
        palette.green
    };
    for index in 0..width {
        if *x >= area.right() {
            return;
        }
        let (glyph, style) = if index < filled {
            ("█", Style::default().fg(color))
        } else {
            ("░", Style::default().fg(palette.surface1))
        };
        put_text(buffer, *x, area.y, 1, glyph, style);
        *x += 1;
    }
}

/// `812M`, `2.1G`.
fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;
    if bytes >= GIB {
        format!("{:.1}G", bytes / GIB)
    } else {
        format!("{:.0}M", bytes / MIB)
    }
}

#[cfg(test)]
mod host_stats_tests {
    use super::*;
    use crate::host_stats::{HostStats, ProcessUsage};

    #[test]
    fn gauge_shows_usage_and_the_top_processes() {
        let stats = HostStats {
            cpu_percent: 23.4,
            memory_used: 18 * 1024 * 1024 * 1024,
            memory_total: 32 * 1024 * 1024 * 1024,
            top_cpu: vec![
                ProcessUsage {
                    name: "claude".into(),
                    cpu_percent: 12.0,
                    memory_bytes: 0,
                },
                ProcessUsage {
                    name: "node".into(),
                    cpu_percent: 5.0,
                    memory_bytes: 0,
                },
            ],
            top_memory: vec![ProcessUsage {
                name: "chrome".into(),
                cpu_percent: 0.0,
                memory_bytes: 812 * 1024 * 1024,
            }],
            memory_history: Vec::new(),
        };
        let palette = crate::app::state::Palette::catppuccin();
        let area = Rect::new(0, 0, 40, HOST_STATS_ROWS);
        let mut buffer = Buffer::empty(area);
        render_host_stats(&mut buffer, area, &stats, &palette);
        let line = |y: u16| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
        };
        assert!(line(0).starts_with(" cpu  23% "), "{}", line(0));
        assert!(line(0).contains("mem 18.0G/32.0G"), "{}", line(0));
        assert!(line(0).contains('█'), "{}", line(0));
        assert_eq!(line(1), format!(" cpu: claude{}12% ", " ".repeat(24)));
        assert_eq!(line(2), format!("      node{}5% ", " ".repeat(27)));
        assert_eq!(line(3), format!(" mem: chrome{}812M ", " ".repeat(23)));
        assert_eq!(line(4).trim_end(), "");
    }

    #[test]
    fn memory_history_rises_from_the_bottom_left_to_the_top_right() {
        const GIB: u64 = 1 << 30;
        let stats = HostStats {
            memory_total: 32 * GIB,
            memory_history: (10..=20).map(|used| used * GIB).collect(),
            ..HostStats::default()
        };
        let palette = crate::app::state::Palette::catppuccin();
        let area = Rect::new(0, 0, 40, HISTORY_ROWS);
        let mut buffer = Buffer::empty(area);
        render_memory_history(&mut buffer, area, &stats, &palette);
        let line = |y: u16| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_owned())
                .collect::<String>()
        };
        let drawn = |x: u16, y: u16| {
            buffer[(x, y)]
                .symbol()
                .chars()
                .any(|c| ('\u{2801}'..='\u{28ff}').contains(&c))
        };
        assert!(line(0).starts_with("  20.0G "), "{}", line(0));
        assert!(line(1).starts_with("  10.0G "), "{}", line(1));
        // Eleven points fill the last six cells, newest at the right edge.
        assert!(drawn(38, 0) && !drawn(38, 1), "{}\n{}", line(0), line(1));
        assert!(drawn(33, 1) && !drawn(33, 0), "{}\n{}", line(0), line(1));
        assert!(!drawn(32, 0) && !drawn(32, 1), "{}\n{}", line(0), line(1));
    }

    #[test]
    fn a_short_section_drops_the_graph_before_the_gauge() {
        let fits = WORKSPACE_HEADER_ROWS + HOST_STATS_ROWS + 3;
        assert_eq!(host_stats_rows(fits, 0), HOST_STATS_ROWS);
        assert_eq!(host_stats_rows(fits - 1, 0), HOST_STATS_ROWS - HISTORY_ROWS);
        assert_eq!(host_stats_rows(fits - HISTORY_ROWS - 1, 0), 0);
    }
}
