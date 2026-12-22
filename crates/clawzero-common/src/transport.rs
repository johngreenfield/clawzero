use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::ClawZeroError;

const PAIRING_SETUP_URL_PREFIX: &str = "oc-pair://";
const PAIRING_SETUP_MAX_URLS: usize = 8;
const MAX_SETUP_CODE_LEN: usize = 8192;

/// Decoded `openclaw qr` pairing setup payload (`src/pairing/setup-code-payload.ts`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingSetupPayload {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urls: Option<Vec<String>>,
    pub bootstrap_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

impl fmt::Debug for PairingSetupPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingSetupPayload")
            .field("url", &self.url)
            .field("urls", &self.urls)
            .field("bootstrap_token", &"[REDACTED]")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("tls_fingerprint", &self.tls_fingerprint)
            .finish()
    }
}

/// Normalize a SHA-256 TLS certificate fingerprint (`sha256:` prefix and `:` colons optional)
/// to 64 lowercase hexadecimal characters.
pub fn normalize_tls_fingerprint(raw: &str) -> Result<String, ClawZeroError> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);

    if stripped.len() == 64 && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(stripped.to_ascii_lowercase());
    }

    // Colon-separated 32 byte pairs: "aa:bb:..." (95 chars)
    let parts: Vec<&str> = stripped.split(':').collect();
    if parts.len() == 32
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Ok(parts.concat().to_ascii_lowercase());
    }

    Err(ClawZeroError::Transport(
        "invalid TLS fingerprint; expected 64 hex chars or 32 colon-separated hex bytes"
            .to_string(),
    ))
}

/// Validate and normalize an OpenClaw Gateway WebSocket URL against ClawZero's transport policy:
/// - `wss://` is allowed for all valid hosts.
/// - `ws://` is allowed ONLY for loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `::1`),
///   RFC1918 private LAN IPv4 (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`),
///   link-local/ULA (`169.254.0.0/16`, `fe80::/10`, `fc00::/7`), and Bonjour/mDNS (`*.local`).
/// - `ws://` is REJECTED for Tailscale (`100.64.0.0/10`, `*.ts.net`) and all public hosts.
pub fn validate_gateway_url(raw: &str) -> Result<String, ClawZeroError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ClawZeroError::Transport(
            "gateway URL must not be empty".to_string(),
        ));
    }

    let parsed = Url::parse(trimmed)
        .map_err(|e| ClawZeroError::Transport(format!("invalid gateway URL: {e}")))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ClawZeroError::Transport(
            "gateway URL must not contain embedded credentials".to_string(),
        ));
    }

    let scheme = parsed.scheme();
    if scheme != "ws" && scheme != "wss" {
        return Err(ClawZeroError::Transport(format!(
            "unsupported gateway URL scheme '{scheme}'; expected ws:// or wss://"
        )));
    }

    let host_str = parsed
        .host_str()
        .ok_or_else(|| ClawZeroError::Transport("gateway URL is missing host".to_string()))?;

    if scheme == "ws" && !is_cleartext_ws_allowed_host(host_str) {
        return Err(ClawZeroError::Transport(format!(
            "plaintext ws:// is not allowed for host '{host_str}'; use wss:// for Tailscale and public hosts"
        )));
    }

    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = if parsed.path() == "/" {
        ""
    } else {
        parsed.path()
    };
    let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();

    Ok(format!("{scheme}://{host_str}{port}{path}{query}"))
}

fn normalize_host_for_policy(host: &str) -> String {
    let mut normalized = host.trim().to_ascii_lowercase();
    if normalized.starts_with('[') && normalized.ends_with(']') {
        normalized = normalized[1..normalized.len() - 1].to_string();
    }
    while normalized.ends_with('.') {
        normalized.pop();
    }
    if let Some(zone_idx) = normalized.find('%') {
        normalized.truncate(zone_idx);
    }
    normalized
}

fn is_cgnat_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    // 100.64.0.0/10 (RFC 6598, used by Tailscale)
    a == 100 && (64..=127).contains(&b)
}

fn is_rfc1918_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_private_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let first = ip.segments()[0];
    // fe80::/10 link-local or fc00::/7 unique local (ULA)
    (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00
}

fn is_cleartext_ws_allowed_host(host: &str) -> bool {
    let normalized = normalize_host_for_policy(host);
    if normalized.is_empty() {
        return false;
    }

    // Loopback hostnames
    if normalized == "localhost" || normalized.ends_with(".localhost") {
        return true;
    }

    // Explicit Tailscale MagicDNS rejection
    if normalized.ends_with(".ts.net") {
        return false;
    }

    // Bonjour / mDNS local hostname (must have a label before ".local")
    if let Some(prefix) = normalized.strip_suffix(".local") {
        if !prefix.is_empty() {
            return true;
        }
    }

    // IP literal checks
    if let Ok(ip) = normalized.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                if is_cgnat_ipv4(v4) {
                    return false;
                }
                v4.is_loopback() || is_rfc1918_ipv4(v4) || v4.is_link_local()
            }
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    if is_cgnat_ipv4(mapped) {
                        return false;
                    }
                    return mapped.is_loopback()
                        || is_rfc1918_ipv4(mapped)
                        || mapped.is_link_local();
                }
                is_private_ipv6(v6)
            }
        };
    }

    false
}

/// Encode a [`PairingSetupPayload`] to the unpadded base64url setup code emitted by `openclaw qr`.
pub fn encode_pairing_setup_code(payload: &PairingSetupPayload) -> Result<String, ClawZeroError> {
    let json = serde_json::to_vec(payload)
        .map_err(|e| ClawZeroError::Protocol(format!("failed to encode setup payload: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(json))
}

/// Parse and validate an `openclaw qr` setup code (raw unpadded base64url or `oc-pair://...`).
///
/// Enforces Gateway URL transport policy (`validate_gateway_url`) on `url` and all `urls`,
/// validates `bootstrapToken`, optional `tlsFingerprint`, and optional `expiresAtMs`.
pub fn decode_pairing_setup_code(
    input: &str,
    now_ms: Option<u64>,
    allow_expired: bool,
) -> Result<PairingSetupPayload, ClawZeroError> {
    let trimmed = input.trim();
    let code = if trimmed.len() >= PAIRING_SETUP_URL_PREFIX.len()
        && trimmed[..PAIRING_SETUP_URL_PREFIX.len()].eq_ignore_ascii_case(PAIRING_SETUP_URL_PREFIX)
    {
        &trimmed[PAIRING_SETUP_URL_PREFIX.len()..]
    } else {
        trimmed
    };

    if code.is_empty()
        || code.len() > MAX_SETUP_CODE_LEN
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ClawZeroError::Protocol(
            "invalid pairing setup code format".to_string(),
        ));
    }

    let raw_bytes = URL_SAFE_NO_PAD
        .decode(code)
        .map_err(|e| ClawZeroError::Protocol(format!("invalid base64url setup code: {e}")))?;

    let mut payload: PairingSetupPayload = serde_json::from_slice(&raw_bytes)
        .map_err(|e| ClawZeroError::Protocol(format!("invalid setup code JSON payload: {e}")))?;

    payload.url = validate_gateway_url(&payload.url)?;

    if payload.bootstrap_token.trim().is_empty() {
        return Err(ClawZeroError::Protocol(
            "setup code is missing bootstrapToken".to_string(),
        ));
    }
    payload.bootstrap_token = payload.bootstrap_token.trim().to_string();

    if let Some(urls) = payload.urls {
        if urls.is_empty() || urls.len() > PAIRING_SETUP_MAX_URLS {
            return Err(ClawZeroError::Protocol(format!(
                "setup code urls must contain 1..={PAIRING_SETUP_MAX_URLS} entries"
            )));
        }
        let mut validated_urls = Vec::with_capacity(urls.len());
        for candidate in urls {
            validated_urls.push(validate_gateway_url(&candidate)?);
        }
        payload.urls = Some(validated_urls);
    }

    if let Some(expires_at_ms) = payload.expires_at_ms {
        if !allow_expired {
            let current_ms = now_ms.unwrap_or_else(current_epoch_ms);
            if expires_at_ms <= current_ms {
                return Err(ClawZeroError::Protocol(
                    "pairing setup code has expired".to_string(),
                ));
            }
        }
    }

    if let Some(ref fp) = payload.tls_fingerprint {
        payload.tls_fingerprint = Some(normalize_tls_fingerprint(fp)?);
    }

    Ok(payload)
}

fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_ws_for_loopback_rfc1918_and_mdns_local() {
        let allowed = [
            "ws://127.0.0.1:18789",
            "ws://localhost:18789",
            "ws://[::1]:18789",
            "ws://10.0.0.5:18789",
            "ws://172.16.4.2:18789",
            "ws://172.31.255.1:18789",
            "ws://192.168.1.42:18789",
            "ws://openclaw-host.local:18789",
            "wss://gateway.tail1234.ts.net",
            "wss://100.64.0.1:18789",
            "wss://gateway.example.com/ws",
        ];

        for url in allowed {
            assert!(
                validate_gateway_url(url).is_ok(),
                "expected URL to be allowed: {url}"
            );
        }
    }

    #[test]
    fn rejects_ws_for_tailscale_public_and_invalid_urls() {
        let rejected = [
            "ws://100.64.0.1:18789",
            "ws://100.100.100.100:18789",
            "ws://100.127.255.254:18789",
            "ws://my-mac.tail1234.ts.net:18789",
            "ws://8.8.8.8:18789",
            "ws://gateway.example.com:18789",
            "ws://172.32.0.1:18789",
            "http://192.168.1.10:18789",
            "https://gateway.example.com",
            "wss://user:pass@gateway.example.com",
            "ws://.local:18789",
            "",
        ];

        for url in rejected {
            assert!(
                validate_gateway_url(url).is_err(),
                "expected URL to be rejected: {url}"
            );
        }
    }

    #[test]
    fn decodes_valid_openclaw_qr_setup_code_and_redacts_token() {
        let payload = PairingSetupPayload {
            url: "wss://mac.tail1234.ts.net".to_string(),
            urls: Some(vec![
                "wss://mac.tail1234.ts.net".to_string(),
                "ws://192.168.1.50:18789".to_string(),
            ]),
            bootstrap_token: "boot-secret-token-999".to_string(),
            expires_at_ms: Some(2_000_000_000_000),
            tls_fingerprint: Some(
                "sha256:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99"
                    .to_string(),
            ),
        };

        let code = encode_pairing_setup_code(&payload).expect("encode setup code");
        let prefixed = format!("oc-pair://{code}");

        let decoded = decode_pairing_setup_code(&prefixed, Some(1_737_264_000_000), false)
            .expect("decode valid setup code");
        assert_eq!(decoded.url, "wss://mac.tail1234.ts.net");
        assert_eq!(decoded.urls.as_ref().map(Vec::len), Some(2));
        assert_eq!(decoded.bootstrap_token, "boot-secret-token-999");
        assert_eq!(
            decoded.tls_fingerprint.as_deref(),
            Some("aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899")
        );

        let dbg_out = format!("{decoded:?}");
        assert!(!dbg_out.contains("boot-secret-token-999"));
        assert!(dbg_out.contains("[REDACTED]"));

        // Expired setup code must be rejected when allow_expired = false.
        let expired = decode_pairing_setup_code(&code, Some(2_000_000_000_001), false);
        assert!(expired.is_err());

        // Allowed when allow_expired = true.
        assert!(decode_pairing_setup_code(&code, Some(2_000_000_000_001), true).is_ok());
    }

    #[test]
    fn rejects_openclaw_qr_code_with_insecure_tailscale_ws_url() {
        let bad = PairingSetupPayload {
            url: "ws://mac.tail1234.ts.net:18789".to_string(),
            urls: None,
            bootstrap_token: "boot-tok".to_string(),
            expires_at_ms: None,
            tls_fingerprint: None,
        };
        let code = encode_pairing_setup_code(&bad).expect("encode bad setup code");
        assert!(decode_pairing_setup_code(&code, None, true).is_err());
    }
}
