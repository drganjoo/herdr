use super::*;

#[derive(Default)]
pub(super) struct SplitSubscription {
    peer: Option<Peer>,
}

struct Peer {
    endpoint: endpoint::ClientEndpointId,
    generation: u64,
    boot_id: String,
    size: protocol::ClientSurfaceSize,
    cell_size: (u32, u32),
}

impl SplitSubscription {
    pub(super) fn reconcile(
        &mut self,
        state: &ClientState,
        endpoints: &mut endpoint::EndpointRegistry,
    ) {
        let desired = state.shell.as_ref().and_then(|shell| {
            let (endpoint, size) =
                shell.split_peer(state.reported_size.0, state.reported_size.1)?;
            let connection = endpoints.connection(endpoint)?;
            if !connection.negotiation.supports_surface_interest()
                || !shell.endpoint_is_online(endpoint)
            {
                return None;
            }
            let (boot_id, _) = shell.endpoint_snapshot_identity(endpoint, connection.generation)?;
            Some((endpoint, connection.generation, boot_id, size))
        });
        if let (Some(peer), Some((endpoint, generation, boot_id, size))) = (&self.peer, desired) {
            if &peer.endpoint == endpoint
                && peer.generation == generation
                && peer.boot_id == boot_id
                && peer.size == size
                && peer.cell_size == state.reported_cell_size
            {
                return;
            }
        }
        let mut needs_subscription = true;
        if let Some(previous) = self.peer.take() {
            let same_connection = desired.is_some_and(|(endpoint, generation, boot_id, _)| {
                endpoint == &previous.endpoint
                    && generation == previous.generation
                    && boot_id == previous.boot_id
            });
            if same_connection {
                needs_subscription = false;
            } else if endpoints.active_id() != &previous.endpoint
                && endpoints.accepts(&previous.endpoint, previous.generation)
            {
                previous.set_interest(endpoints, false);
            }
        }
        let Some((endpoint, generation, boot_id, size)) = desired else {
            return;
        };
        let peer = Peer {
            endpoint: endpoint.clone(),
            generation,
            boot_id: boot_id.to_owned(),
            size,
            cell_size: state.reported_cell_size,
        };
        let resize = ClientMessage::ClientShellResize {
            cell_width_px: peer.cell_size.0,
            cell_height_px: peer.cell_size.1,
            surface_size: peer.size,
            pixel_mouse: false,
        };
        if endpoints.send_to(&peer.endpoint, &resize) != endpoint::EndpointSendOutcome::Sent {
            return;
        }
        if needs_subscription {
            if !peer.set_interest(endpoints, true) {
                return;
            }
            endpoints.send_to(
                &peer.endpoint,
                &ClientMessage::ClientShellFocus { focused: false },
            );
        }
        self.peer = Some(peer);
    }

    pub(super) fn handoff_to(&mut self, endpoint: &endpoint::ClientEndpointId) {
        // The ordinary activation owns this subscription until it commits or rolls back.
        self.peer.take_if(|peer| &peer.endpoint == endpoint);
    }

    pub(super) fn accepts(&self, endpoint: &endpoint::ClientEndpointId, generation: u64) -> bool {
        self.peer
            .as_ref()
            .is_some_and(|peer| &peer.endpoint == endpoint && peer.generation == generation)
    }

    pub(super) fn receive_surface(
        &self,
        state: &mut ClientState,
        endpoint: &endpoint::ClientEndpointId,
        generation: u64,
        surface: protocol::PaneSurfaceFrame,
    ) {
        let Some(peer) = &self.peer else { return };
        if surface.boot_id != peer.boot_id
            || (surface.frame.width, surface.frame.height) != (peer.size.cols, peer.size.rows)
        {
            return;
        }
        if let Some(shell) = state.shell.as_mut() {
            shell.store_split_surface(endpoint, generation, surface);
            present(state);
        }
    }

    pub(super) fn receive_patch(
        &self,
        state: &mut ClientState,
        endpoint: &endpoint::ClientEndpointId,
        generation: u64,
        patch: &protocol::PaneSurfacePatch,
    ) {
        if state
            .shell
            .as_mut()
            .is_some_and(|shell| shell.patch_split_surface(endpoint, generation, patch))
        {
            present(state);
        }
    }
}

fn present(state: &mut ClientState) {
    let frame = state
        .shell
        .as_mut()
        .and_then(|shell| shell.compose(state.reported_size.0, state.reported_size.1));
    if let Some(frame) = frame {
        state.present_frozen_chrome(frame);
    }
}

impl Peer {
    fn set_interest(&self, endpoints: &mut endpoint::EndpointRegistry, active: bool) -> bool {
        endpoint::surface_interest_request(&self.boot_id, format!("split-view:{active}"), active)
            .is_ok_and(|request| {
                endpoints.send_to(&self.endpoint, &request) == endpoint::EndpointSendOutcome::Sent
            })
    }
}
