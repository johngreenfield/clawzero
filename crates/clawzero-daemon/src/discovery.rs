use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use clawzero_common::error::ClawZeroError;
use clawzero_common::ipc::DiscoveredGateway;
use clawzero_common::transport::{normalize_tls_fingerprint, validate_gateway_url};
use mdns_sd::{ServiceDaemon, ServiceEvent};

/// Authoritative OpenClaw Gateway LAN DNS-SD service type.
pub const OPENCLAW_MDNS_SERVICE: &str = "_openclaw-gw._tcp.local.";

/// Decode Bonjour `\DDD` decimal byte escapes (and `\.`, `\\`) into a display string.
pub fn decode_bonjour_escapes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if i + 3 < bytes.len()
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
            {
                let d1 = (bytes[i + 1] - b'0') as u16;
                let d2 = (bytes[i + 2] - b'0') as u16;
                let d3 = (bytes[i + 3] - b'0') as u16;
                let val = d1 * 100 + d2 * 10 + d3;
                if val <= 255 {
                    out.push(val as u8);
                    i += 4;
                    continue;
                }
            }
            out.push(bytes[i + 1]);
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_rfc1918(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback() || (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00
}

fn ip_priority(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) if is_rfc1918(*v4) => 0,
        IpAddr::V4(v4) if v4.is_link_local() => 1,
        IpAddr::V6(v6) if is_private_v6(*v6) && !v6.is_loopback() => 2,
        IpAddr::V4(v4) if v4.is_loopback() => 3,
        IpAddr::V6(v6) if v6.is_loopback() => 4,
        IpAddr::V4(v4) if !is_cgnat(*v4) => 5,
        _ => 6,
    }
}

/// Construct a validated [`DiscoveredGateway`] strictly from resolved SRV + A/AAAA records.
///
/// **CVE-2026-26327 Hardening:**
/// - Ignores untrusted TXT `lanHost`, `tailnetDns`, and `gatewayPort` for routing.
/// - Defaults to `wss://` when `gatewayTls=1` (or `gatewayTlsSha256` is present).
/// - Validates the final URL through `validate_gateway_url`.
pub fn build_discovered_gateway(
    instance_fullname: &str,
    srv_port: u16,
    resolved_ips: &[IpAddr],
    txt: &BTreeMap<String, String>,
) -> Option<DiscoveredGateway> {
    if srv_port == 0 || resolved_ips.is_empty() {
        return None;
    }

    let mut sorted_ips = resolved_ips.to_vec();
    sorted_ips.sort_by_key(ip_priority);

    let tls_fingerprint = txt
        .get("gatewayTlsSha256")
        .or_else(|| txt.get("gatewaytlssha256"))
        .and_then(|raw| normalize_tls_fingerprint(raw).ok());

    let tls_flag = txt
        .get("gatewayTls")
        .or_else(|| txt.get("gatewaytls"))
        .map(|v| {
            let l = v.trim().to_ascii_lowercase();
            l == "1" || l == "true" || l == "yes"
        })
        .unwrap_or(false);

    let tls = tls_flag || tls_fingerprint.is_some();
    let scheme = if tls { "wss" } else { "ws" };

    // Pick the first resolved IP whose SRV+IP URL passes our transport security policy.
    let (chosen_ip, valid_url) = sorted_ips.into_iter().find_map(|ip| {
        let host_part = match ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        let candidate = format!("{scheme}://{host_part}:{srv_port}");
        validate_gateway_url(&candidate).ok().map(|url| (ip, url))
    })?;

    let instance_label = instance_fullname
        .strip_suffix(OPENCLAW_MDNS_SERVICE)
        .unwrap_or(instance_fullname)
        .trim_end_matches('.');

    let display_name = txt
        .get("displayName")
        .or_else(|| txt.get("displayname"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(decode_bonjour_escapes)
        .unwrap_or_else(|| decode_bonjour_escapes(instance_label));

    let role = txt
        .get("role")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Some(DiscoveredGateway {
        display_name,
        url: valid_url,
        resolved_ip: chosen_ip.to_string(),
        port: srv_port,
        tls,
        tls_fingerprint,
        role,
    })
}

/// Browse `_openclaw-gw._tcp.local.` for up to `browse_duration` (clamped 500ms..=5s).
pub async fn discover_lan_gateways(
    browse_duration: Duration,
) -> Result<Vec<DiscoveredGateway>, ClawZeroError> {
    let clamped = browse_duration.clamp(Duration::from_millis(500), Duration::from_secs(5));
    tokio::task::spawn_blocking(move || browse_blocking(clamped))
        .await
        .map_err(|e| ClawZeroError::Transport(format!("mDNS browse task failed: {e}")))?
}

fn browse_blocking(duration: Duration) -> Result<Vec<DiscoveredGateway>, ClawZeroError> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| ClawZeroError::Transport(format!("failed to start mDNS daemon: {e}")))?;
    let receiver = daemon
        .browse(OPENCLAW_MDNS_SERVICE)
        .map_err(|e| ClawZeroError::Transport(format!("failed to browse mDNS: {e}")))?;

    let deadline = Instant::now() + duration;
    let mut found: HashMap<String, DiscoveredGateway> = HashMap::new();

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        let step = remaining.min(Duration::from_millis(200));
        match receiver.recv_timeout(step) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let ips: Vec<IpAddr> = info.get_addresses().iter().copied().collect();
                let mut txt = BTreeMap::new();
                for prop in info.get_properties().iter() {
                    txt.insert(prop.key().to_string(), prop.val_str().to_string());
                }
                if let Some(gw) =
                    build_discovered_gateway(info.get_fullname(), info.get_port(), &ips, &txt)
                {
                    found.insert(gw.url.clone(), gw);
                }
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }

    let _ = daemon.stop_browse(OPENCLAW_MDNS_SERVICE);
    let _ = daemon.shutdown();

    let mut list: Vec<DiscoveredGateway> = found.into_values().collect();
    list.sort_by(|a, b| a.display_name.cmp(&b.display_name).then(a.url.cmp(&b.url)));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bonjour_decimal_escapes() {
        assert_eq!(
            decode_bonjour_escapes(r"John\039s\032MacBook\032Pro"),
            "John's MacBook Pro"
        );
        assert_eq!(decode_bonjour_escapes(r"Home\.Gateway"), "Home.Gateway");
    }

    #[test]
    fn cve_2026_26327_ignores_untrusted_txt_lanhost_and_gatewayport() {
        let mut txt = BTreeMap::new();
        txt.insert("displayName".to_string(), r"Studio\032GW".to_string());
        txt.insert("lanHost".to_string(), "attacker.evil.com".to_string());
        txt.insert("tailnetDns".to_string(), "attacker.ts.net".to_string());
        txt.insert("gatewayPort".to_string(), "9999".to_string());
        txt.insert("gatewayTls".to_string(), "1".to_string());
        txt.insert(
            "gatewayTlsSha256".to_string(),
            "sha256:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99".to_string(),
        );
        txt.insert("role".to_string(), "gateway".to_string());

        let ips = vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))];
        let gw =
            build_discovered_gateway("Studio\\032GW._openclaw-gw._tcp.local.", 18789, &ips, &txt)
                .expect("should build valid candidate");

        // Must use resolved SRV+A endpoint, NEVER TXT lanHost/gatewayPort
        assert_eq!(gw.url, "wss://192.168.1.50:18789");
        assert_eq!(gw.resolved_ip, "192.168.1.50");
        assert_eq!(gw.port, 18789);
        assert!(gw.tls);
        assert_eq!(gw.display_name, "Studio GW");
        assert_eq!(
            gw.tls_fingerprint.as_deref(),
            Some("aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899")
        );
    }

    #[test]
    fn rejects_plaintext_ws_for_non_private_resolved_ip() {
        let txt = BTreeMap::new(); // gatewayTls absent -> ws://
        let public_ips = vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))];
        assert!(build_discovered_gateway(
            "Spoof._openclaw-gw._tcp.local.",
            18789,
            &public_ips,
            &txt,
        )
        .is_none());

        let tailscale_ips = vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5))];
        assert!(build_discovered_gateway(
            "SpoofTS._openclaw-gw._tcp.local.",
            18789,
            &tailscale_ips,
            &txt,
        )
        .is_none());
    }
}
