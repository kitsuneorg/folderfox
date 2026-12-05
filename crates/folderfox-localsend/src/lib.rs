//! `folderfox-localsend`: native LocalSend Protocol v2 service for FolderFox.
//!
//! Interoperates directly with official LocalSend apps on Android, iOS,
//! Windows, macOS, and Linux over LAN (UDP multicast `224.0.0.167:53317` +
//! HTTPS REST with self-signed TLS fingerprint verification).

pub mod discovery;
pub mod http;
pub mod proto;
pub mod session;
pub mod tls;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::http::{OfferHandler, ProgressHandler};
use crate::session::Limits;
use crate::proto::{DEFAULT_PORT, DeviceInfo, PROTOCOL_VERSION, Peer};

/// Running LocalSend node (UDP discovery + HTTPS server).
pub struct LocalSendNode {
    pub me: DeviceInfo,
    /// PIN senders must supply (when set).
    pub pin: Option<String>,
    identity: tls::Identity,
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    stop: Arc<AtomicBool>,
    _http: std::thread::JoinHandle<()>,
    _udp: Option<std::thread::JoinHandle<()>>,
}

impl LocalSendNode {
    pub fn start(
        alias: String,
        pin: Option<String>,
        on_offer: OfferHandler,
        on_progress: Option<ProgressHandler>,
        limits: Limits,
    ) -> Result<Self, String> {
        let identity = tls::generate_identity()?;
        let os_model = if cfg!(windows) { "Windows" } else { "Linux" };
        let mut me = DeviceInfo {
            alias,
            version: PROTOCOL_VERSION.into(),
            device_model: Some(os_model.into()),
            device_type: Some("desktop".into()),
            fingerprint: identity.fingerprint.clone(),
            port: DEFAULT_PORT,
            protocol: "https".into(),
            download: false,
            announce: None,
        };
        let peers = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (port, http_thread) = http::start_server(
            me.clone(),
            identity.clone(),
            pin.clone(),
            peers.clone(),
            on_offer,
            on_progress,
            limits,
            stop.clone(),
        )?;
        me.port = port;
        let udp = discovery::start_discovery(me.clone(), peers.clone(), stop.clone()).ok();
        Ok(Self { me, pin, identity, peers, stop, _http: http_thread, _udp: udp })
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.peers
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn send(
        &self,
        peer: &Peer,
        files: &[PathBuf],
        pin: Option<&str>,
        cancel: &AtomicBool,
        on_progress: impl Fn(http::TransferProgress),
    ) -> Result<(), String> {
        http::send_files(&self.me, &self.identity, peer, files, pin, cancel, on_progress)
    }
}

impl Drop for LocalSendNode {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
