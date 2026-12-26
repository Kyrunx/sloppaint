//! Optional UDP LAN discovery responder for zero-config PC <-> tablet pairing on local Wi-Fi.

use std::net::SocketAddr;

use collab_proto::{LAN_BEACON_QUERY, LAN_BEACON_REPLY_PREFIX};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

pub struct LanBeaconController {
    enabled: bool,
    lan_port: u16,
    ws_port: u16,
    task: Option<JoinHandle<()>>,
}

impl LanBeaconController {
    pub fn new(ws_port: u16, lan_port: u16) -> Self {
        Self {
            enabled: false,
            lan_port,
            ws_port,
            task: None,
        }
    }

    pub fn apply(&mut self, enabled: bool, lan_port: u16) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        self.enabled = enabled;
        self.lan_port = lan_port;
        if enabled {
            let ws_port = self.ws_port;
            self.task = Some(tokio::spawn(run_lan_beacon(lan_port, ws_port)));
        } else {
            log::info!("LAN discovery beacon disabled");
        }
    }

    pub fn set_ws_port(&mut self, ws_port: u16) {
        self.ws_port = ws_port;
        if self.enabled {
            self.apply(true, self.lan_port);
        }
    }

    pub fn status(&self) -> (bool, u16) {
        (self.enabled, self.lan_port)
    }
}

impl Drop for LanBeaconController {
    fn drop(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
    }
}

pub async fn run_lan_beacon(lan_port: u16, ws_port: u16) {
    let bind_addr = SocketAddr::from(([0, 0, 0, 0], lan_port));
    let sock = match UdpSocket::bind(bind_addr).await {
        Ok(s) => s,
        Err(err) => {
            log::warn!("LAN beacon disabled (failed binding UDP {bind_addr}): {err}");
            return;
        }
    };
    log::info!("LAN discovery beacon listening on UDP {bind_addr} (advertising ws port {ws_port})");
    let mut reply = Vec::with_capacity(32);
    reply.extend_from_slice(LAN_BEACON_REPLY_PREFIX);
    reply.extend_from_slice(ws_port.to_string().as_bytes());
    let mut buf = [0u8; 64];
    loop {
        let Ok((len, src)) = sock.recv_from(&mut buf).await else {
            continue;
        };
        if buf.get(..len) == Some(LAN_BEACON_QUERY) {
            let _ = sock.send_to(&reply, src).await;
        }
    }
}
