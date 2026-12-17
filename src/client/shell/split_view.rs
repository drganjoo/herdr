use super::*;

pub(super) struct SplitView {
    remote: ClientEndpointId,
    surface: Option<(ClientEndpointId, u64, PaneSurfaceFrame)>,
}

impl SplitView {
    fn contains(&self, endpoint: &ClientEndpointId) -> bool {
        endpoint.is_local() || endpoint == &self.remote
    }
}

impl ClientShellState {
    pub(super) fn split_areas(&self, layout: ClientShellLayout) -> Option<(Rect, Rect)> {
        let area = layout.pane_surface;
        let split = self.split_view.as_ref()?;
        if !split.contains(&self.active_endpoint_id)
            || layout.mobile_header.height > 0
            || area.width < 17
            || area.height < 2
        {
            return None;
        }
        let width = (area.width - 1) / 2;
        let local = Rect::new(area.x, area.y + 1, width, area.height - 1);
        let remote = Rect::new(area.right() - width, local.y, width, local.height);
        Some(if self.active_endpoint_id.is_local() {
            (local, remote)
        } else {
            (remote, local)
        })
    }

    pub(crate) fn split_peer(
        &self,
        cols: u16,
        rows: u16,
    ) -> Option<(&ClientEndpointId, ClientSurfaceSize)> {
        let (_, peer) = self.split_areas(self.unsplit_layout(cols, rows))?;
        let split = self.split_view.as_ref()?;
        let endpoint = if self.active_endpoint_id.is_local() {
            &split.remote
        } else {
            &ClientEndpointId::Local
        };
        Some((
            endpoint,
            ClientSurfaceSize {
                cols: peer.width,
                rows: peer.height,
            },
        ))
    }

    pub(super) fn retain_split_machine(&mut self, profiles: &[SavedSshEndpoint]) {
        if self.split_view.as_ref().is_some_and(|split| {
            !profiles.iter().any(|profile| {
                profile.enabled
                    && matches!(&split.remote, ClientEndpointId::Ssh(id) if id == &profile.id)
            })
        }) {
            self.split_view = None;
        }
    }

    pub(crate) fn close_split_for_other_machine(&mut self, endpoint: &ClientEndpointId) -> bool {
        if self
            .split_view
            .as_ref()
            .is_some_and(|split| !split.contains(endpoint))
        {
            self.split_view = None;
            self.invalidate_pane_surface();
            return true;
        }
        false
    }

    pub(super) fn open_machine_split_menu(&mut self, point: (u16, u16)) -> bool {
        let Some(hit) = self
            .hits
            .machines
            .iter()
            .find(|hit| !hit.endpoint_id.is_local() && super::contains(hit.rect, point))
        else {
            return false;
        };
        let split = self
            .split_view
            .as_ref()
            .is_some_and(|split| split.remote == hit.endpoint_id);
        if !split
            && (!self.endpoint_is_online(&hit.endpoint_id)
                || !(self.active_endpoint_id.is_local()
                    || self.active_endpoint_id == hit.endpoint_id))
        {
            return false;
        }
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Machine {
                endpoint_id: hit.endpoint_id.clone(),
                split,
            },
            x: point.0,
            y: point.1,
            highlighted: 0,
        }));
        true
    }

    pub(super) fn toggle_machine_split_from_keyboard(&mut self, outcome: &mut ClientShellInput) {
        if let Some(split) = self.split_view.as_ref() {
            self.toggle_machine_split(split.remote.clone(), outcome);
        } else if !self.active_endpoint_id.is_local() {
            self.toggle_machine_split(self.active_endpoint_id.clone(), outcome);
        } else {
            let mut machines = self
                .endpoints
                .iter()
                .filter(|endpoint| endpoint.can_split_with_local());
            match (machines.next(), machines.next()) {
                (Some(machine), None) => {
                    self.toggle_machine_split(machine.endpoint_id.clone(), outcome)
                }
                (Some(_), Some(_)) => {
                    self.overlay = Some(ClientShellOverlay::Navigator(ClientNavigatorOverlay {
                        choose_split_machine: true,
                        ..Default::default()
                    }));
                }
                (None, _) => {
                    self.receive_endpoint_unavailable(
                        "Connect a saved machine to open the side-by-side view".into(),
                    );
                }
            }
        }
    }

    pub(super) fn toggle_machine_split(
        &mut self,
        endpoint_id: ClientEndpointId,
        outcome: &mut ClientShellInput,
    ) {
        self.split_view = if self
            .split_view
            .as_ref()
            .is_some_and(|split| split.remote == endpoint_id)
        {
            None
        } else {
            Some(SplitView {
                remote: endpoint_id,
                surface: None,
            })
        };
        self.invalidate_pane_surface();
        outcome.resize = true;
    }

    pub(super) fn park_split_surface(&mut self, target: &ClientEndpointId) {
        if let Some(split) = self
            .split_view
            .as_mut()
            .filter(|split| split.contains(target))
        {
            split.surface = self
                .pane_surface_generation
                .zip(self.pane_surface.take())
                .map(|(generation, surface)| {
                    (self.active_endpoint_id.clone(), generation, surface)
                });
        }
    }

    pub(crate) fn store_split_surface(
        &mut self,
        endpoint: &ClientEndpointId,
        generation: u64,
        surface: PaneSurfaceFrame,
    ) {
        if let Some(split) = self.split_view.as_mut() {
            split.surface = Some((endpoint.clone(), generation, surface));
        }
    }

    pub(crate) fn patch_split_surface(
        &mut self,
        endpoint: &ClientEndpointId,
        generation: u64,
        patch: &crate::protocol::PaneSurfacePatch,
    ) -> bool {
        self.split_view
            .as_mut()
            .and_then(|split| split.surface.as_mut())
            .is_some_and(|(stored_endpoint, stored_generation, surface)| {
                stored_endpoint == endpoint
                    && *stored_generation == generation
                    && super::surface_patch::apply_split_patch(surface, patch)
            })
    }

    fn visible_split_surface(
        &self,
        endpoint: &ClientEndpointId,
        area: Rect,
    ) -> Option<&PaneSurfaceFrame> {
        let (stored_endpoint, generation, surface) = self.split_view.as_ref()?.surface.as_ref()?;
        // A pane ID is scoped to the endpoint whose snapshot produced its geometry.
        (stored_endpoint == endpoint
            && self.endpoint_is_online(endpoint)
            && self.endpoint_snapshot_matches(
                endpoint,
                *generation,
                &surface.boot_id,
                surface.projection_revision,
            )
            && (surface.frame.width, surface.frame.height) == (area.width, area.height))
            .then_some(surface)
    }

    pub(super) fn draw_split_chrome(&self, buffer: &mut Buffer, active: Rect) {
        let layout = self.unsplit_layout(buffer.area.width, buffer.area.height);
        let area = layout.pane_surface;
        let Some((_, peer)) = self.split_areas(layout) else {
            return;
        };
        let Some((endpoint, _)) = self.split_peer(buffer.area.width, buffer.area.height) else {
            return;
        };
        let palette = &self.config.palette;
        let first = active.right().min(peer.right());
        let last = active.x.max(peer.x);
        buffer.set_style(
            Rect::new(first, area.y, last - first, area.height),
            Style::default().bg(palette.surface1),
        );
        for (rect, machine, style) in [
            (
                active,
                &self.active_endpoint_id,
                Style::default().fg(palette.accent),
            ),
            (peer, endpoint, Style::default().fg(palette.overlay0)),
        ] {
            let label = self.endpoint_label(machine);
            let tab = self
                .endpoints
                .iter()
                .find(|entry| &entry.endpoint_id == machine)
                .and_then(|entry| entry.snapshot.as_deref())
                .and_then(|snapshot| snapshot.tabs.iter().find(|tab| tab.focused));
            let title = tab.map_or_else(
                || label.to_owned(),
                |tab| format!("{label} · {}", tab.label),
            );
            render::put_text(buffer, rect.x, area.y, rect.width, &title, style);
        }
        if self.visible_split_surface(endpoint, peer).is_none() {
            let status = self
                .endpoint_status(endpoint)
                .unwrap_or(ClientEndpointStatus::Connecting);
            let message = if status == ClientEndpointStatus::Online {
                "Waiting for tab"
            } else {
                endpoint_status_presentation(status, palette).1
            };
            render::put_text(
                buffer,
                peer.x,
                peer.y,
                peer.width,
                message,
                Style::default().fg(palette.overlay0),
            );
        }
    }

    pub(super) fn draw_split_surface(&self, frame: &mut FrameData) {
        let Some((endpoint, _)) = self.split_peer(frame.width, frame.height) else {
            return;
        };
        let Some((_, peer)) = self.split_areas(self.unsplit_layout(frame.width, frame.height))
        else {
            return;
        };
        if let Some(surface) = self.visible_split_surface(endpoint, peer) {
            // The focused side supplies the host cursor and graphics.
            blit_pane_surface(frame, &surface.frame, peer);
            frame.cursor = None;
        }
    }

    pub(super) fn focus_split_view(
        &self,
        point: (u16, u16),
        outcome: &mut ClientShellInput,
    ) -> bool {
        let Some((cols, rows)) = self.last_composed_size else {
            return false;
        };
        let Some((endpoint, _)) = self.split_peer(cols, rows) else {
            return false;
        };
        let layout = self.unsplit_layout(cols, rows);
        let Some((_, peer)) = self.split_areas(layout) else {
            return false;
        };
        let header = Rect::new(peer.x, layout.pane_surface.y, peer.width, 1);
        if !super::contains(peer, point) && !super::contains(header, point) {
            return false;
        }
        if !self.endpoint_is_online(endpoint) {
            return true;
        }
        let target = self
            .visible_split_surface(endpoint, peer)
            .and_then(|surface| {
                surface.panes.iter().find(|pane| {
                    let rect = pane.rect;
                    super::contains(
                        Rect::new(peer.x + rect.x, peer.y + rect.y, rect.width, rect.height),
                        point,
                    )
                })
            })
            .map(|pane| ClientEndpointFocusTarget::Pane(pane.pane_id.clone()));
        outcome.actions.push(ClientShellAction::ActivateEndpoint {
            endpoint_id: endpoint.clone(),
            target,
        });
        true
    }
}
