//! UDP multicast discovery for LocalSend v2 (`224.0.0.167:53317`).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use socket2::{Domain, Protocol, Socket, Type};

use crate::proto::{DEFAULT_PORT, DeviceInfo, MULTICAST_ADDR, Peer};
use crate::tls::is_valid_fingerprint;

/// Seconds after which a silent peer is considered gone.
pub const PEER_TTL_SECS: u64 = 45;

#[derive(Debug, PartialEq, Eq)]
pub enum PeerUpdate {
    Inserted,
    Refreshed,
    Rejected(&'static str),
}

/// Adds or refreshes a peer announced by `ip`. The first-seen identity wins:
/// - an https peer must carry a verifiable (64-hex) fingerprint;
/// - a known fingerprint cannot be moved to another address while the old
///   entry is alive, nor downgraded from https to http;
/// - a different fingerprint cannot take over an address that a live peer uses.
pub fn upsert_peer(
    map: &mut HashMap<String, Peer>,
    ip: std::net::IpAddr,
    info: DeviceInfo,
    now: u64,
) -> PeerUpdate {
    let https = !info.protocol.eq_ignore_ascii_case("http");
    if https && !is_valid_fingerprint(&info.fingerprint) {
        return PeerUpdate::Rejected("malformed fingerprint");
    }
    if info.port == 0 {
        return PeerUpdate::Rejected("invalid port");
    }
    let alive = |p: &Peer| now.saturating_sub(p.last_seen_unix) <= PEER_TTL_SECS;
    if let Some(old) = map.get(&info.fingerprint)
        && alive(old)
    {
        if old.ip != ip {
            return PeerUpdate::Rejected("address change for known fingerprint");
        }
        if !old.info.protocol.eq_ignore_ascii_case("http") && !https {
            return PeerUpdate::Rejected("protocol downgrade");
        }
    } else if map
        .values()
        .any(|p| p.ip == ip && p.info.fingerprint != info.fingerprint && alive(p))
    {
        return PeerUpdate::Rejected("address already used by another fingerprint");
    }
    let explicit = map.get(&info.fingerprint).is_some_and(|p| p.explicit);
    let fresh = !map.contains_key(&info.fingerprint);
    map.insert(
        info.fingerprint.clone(),
        Peer { ip, info, last_seen_unix: now, explicit },
    );
    if fresh { PeerUpdate::Inserted } else { PeerUpdate::Refreshed }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Spawns a background UDP multicast listener + announcer for LocalSend peers.
pub fn start_discovery(
    me: DeviceInfo,
    peers: Arc<Mutex<HashMap<String, Peer>>>,
    stop: Arc<AtomicBool>,
) -> Result<std::thread::JoinHandle<()>, String> {
    let mcast: Ipv4Addr = MULTICAST_ADDR.parse().unwrap();
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|e| format!("UDP socket error: {e}"))?;
    let _ = sock.set_reuse_address(true);
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT);
    sock.bind(&bind_addr.into())
        .map_err(|e| format!("UDP bind :{DEFAULT_PORT} failed: {e}"))?;
    let _ = sock.join_multicast_v4(&mcast, &Ipv4Addr::UNSPECIFIED);
    let _ = sock.set_multicast_loop_v4(false);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
    let udp: UdpSocket = sock.into();

    let announce_bytes = serde_json::to_vec(&DeviceInfo {
        announce: Some(true),
        ..me.clone()
    })
    .unwrap_or_default();
    let reply_bytes = serde_json::to_vec(&DeviceInfo {
        announce: Some(false),
        ..me.clone()
    })
    .unwrap_or_default();
    let mcast_target = SocketAddr::V4(SocketAddrV4::new(mcast, DEFAULT_PORT));
    let _ = udp.send_to(&announce_bytes, mcast_target);

    std::thread::Builder::new()
        .name("folderfox-localsend-udp".into())
        .spawn(move || {
            let mut buf = [0u8; 8192];
            let mut last_announce = now_unix();
            while !stop.load(Ordering::Relaxed) {
                let now = now_unix();
                if now.saturating_sub(last_announce) >= 10 {
                    let _ = udp.send_to(&announce_bytes, mcast_target);
                    last_announce = now;
                    // Prune peers silent for > 45 seconds.
                    if let Ok(mut map) = peers.lock() {
                        map.retain(|_, p| now.saturating_sub(p.last_seen_unix) <= PEER_TTL_SECS);
                    }
                }
                let Ok((n, from)) = udp.recv_from(&mut buf) else {
                    continue;
                };
                let Ok(info) = serde_json::from_slice::<DeviceInfo>(&buf[..n]) else {
                    continue;
                };
                if info.fingerprint == me.fingerprint {
                    continue;
                }
                let wants_reply = info.announce.unwrap_or(false);
                if let Ok(mut map) = peers.lock()
                    && let PeerUpdate::Rejected(why) = upsert_peer(&mut map, from.ip(), info, now_unix())
                {
                    eprintln!("localsend: ignored conflicting announce from {} ({why})", from.ip());
                }
                if wants_reply {
                    let _ = udp.send_to(&reply_bytes, from);
                }
            }
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn info(fp: &str, proto: &str) -> DeviceInfo {
        DeviceInfo {
            alias: "x".into(),
            version: "2.1".into(),
            device_model: None,
            device_type: None,
            fingerprint: fp.into(),
            port: 53317,
            protocol: proto.into(),
            download: false,
            announce: None,
        }
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, n))
    }

    #[test]
    fn peer_overwrite_is_refused() {
        let fp_a = "a".repeat(64);
        let fp_b = "b".repeat(64);
        let mut map = HashMap::new();
        assert_eq!(upsert_peer(&mut map, ip(5), info(&fp_a, "https"), 100), PeerUpdate::Inserted);
        // Same fingerprint from another address while alive.
        assert!(matches!(upsert_peer(&mut map, ip(6), info(&fp_a, "https"), 110), PeerUpdate::Rejected(_)));
        // Downgrade to http.
        assert!(matches!(upsert_peer(&mut map, ip(5), info(&fp_a, "http"), 110), PeerUpdate::Rejected(_)));
        // Different fingerprint on the address of a live peer.
        assert!(matches!(upsert_peer(&mut map, ip(5), info(&fp_b, "https"), 110), PeerUpdate::Rejected(_)));
        assert_eq!(map.len(), 1);
        assert_eq!(map[&fp_a].ip, ip(5));
        assert_eq!(map[&fp_a].info.protocol, "https");
        // Legit refresh.
        assert_eq!(upsert_peer(&mut map, ip(5), info(&fp_a, "https"), 120), PeerUpdate::Refreshed);
        // After the entry went silent a new owner is allowed.
        assert_eq!(upsert_peer(&mut map, ip(5), info(&fp_b, "https"), 120 + PEER_TTL_SECS + 1), PeerUpdate::Inserted);
    }

    #[test]
    fn https_peer_needs_valid_fingerprint() {
        let mut map = HashMap::new();
        assert!(matches!(upsert_peer(&mut map, ip(7), info("short", "https"), 1), PeerUpdate::Rejected(_)));
        assert!(map.is_empty());
    }
}
