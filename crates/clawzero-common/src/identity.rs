use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Generate a fresh RFC 4122 UUID v4 string using OS cryptographic randomness (zero extra crates).
pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant 1 (RFC 4122)
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

use crate::error::ClawZeroError;

/// Authoritative OpenClaw Gateway wire protocol version (`packages/gateway-protocol/src/version.ts`).
pub const OPENCLAW_PROTOCOL_VERSION: u32 = 4;

/// Environment variable overriding the persisted credential store path.
pub const CREDENTIALS_PATH_ENV: &str = "CLAWZERO_CREDENTIALS_PATH";

const CREDENTIAL_STORE_SCHEMA_VERSION: u32 = 1;
static CRED_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Normalize optional client metadata (`platform`, `deviceFamily`) to match
/// upstream `normalizeDeviceMetadataForAuth`: trim whitespace and ASCII-lowercase.
pub fn normalize_device_metadata(value: Option<&str>) -> String {
    match value {
        Some(raw) => raw.trim().to_ascii_lowercase(),
        None => String::new(),
    }
}

/// Derive the canonical OpenClaw `deviceId` (lowercase hex SHA-256 of the 32-byte raw public key).
pub fn derive_device_id(raw_public_key: &[u8; 32]) -> String {
    let digest = Sha256::digest(raw_public_key);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Parameters for the OpenClaw v3 pipe-delimited device-auth signing payload
/// (`buildDeviceAuthPayloadV3` in `packages/gateway-client/src/device-auth.ts`).
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceAuthPayloadV3<'a> {
    pub device_id: &'a str,
    pub client_id: &'a str,
    pub client_mode: &'a str,
    pub role: &'a str,
    pub scopes: &'a [&'a str],
    pub signed_at_ms: u64,
    pub token: Option<&'a str>,
    pub nonce: &'a str,
    pub platform: Option<&'a str>,
    pub device_family: Option<&'a str>,
}

impl fmt::Debug for DeviceAuthPayloadV3<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceAuthPayloadV3")
            .field("device_id", &self.device_id)
            .field("client_id", &self.client_id)
            .field("client_mode", &self.client_mode)
            .field("role", &self.role)
            .field("scopes", &self.scopes)
            .field("signed_at_ms", &self.signed_at_ms)
            .field("token", &self.token.map(|_| "[REDACTED]"))
            .field("nonce", &self.nonce)
            .field("platform", &self.platform)
            .field("device_family", &self.device_family)
            .finish()
    }
}

impl DeviceAuthPayloadV3<'_> {
    /// Construct the exact UTF-8 pipe-delimited string signed with Ed25519:
    /// `v3|{deviceId}|{clientId}|{clientMode}|{role}|{scopes}|{signedAtMs}|{token}|{nonce}|{platform}|{deviceFamily}`
    pub fn build_signing_string(&self) -> String {
        let scopes = self.scopes.join(",");
        let token = self.token.unwrap_or("");
        let platform = normalize_device_metadata(self.platform);
        let device_family = normalize_device_metadata(self.device_family);
        format!(
            "v3|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.device_id,
            self.client_id,
            self.client_mode,
            self.role,
            scopes,
            self.signed_at_ms,
            token,
            self.nonce,
            platform,
            device_family,
        )
    }
}

/// Signed `connect.params.device` block matching `ConnectParamsSchema.device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedDeviceChallenge {
    pub id: String,
    pub public_key: String,
    pub signature: String,
    pub signed_at: u64,
    pub nonce: String,
}

/// Ed25519 device identity (32-byte private seed + derived `deviceId` and base64url public key).
#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    device_id: String,
    public_key_b64url: String,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id)
            .field("public_key", &self.public_key_b64url)
            .field("private_key", &"[REDACTED]")
            .finish()
    }
}

impl DeviceIdentity {
    /// Generate a fresh Ed25519 keypair from OS cryptographic randomness.
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::from_signing_key(signing_key)
    }

    /// Reconstruct a `DeviceIdentity` deterministically from a 32-byte Ed25519 private seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self::from_signing_key(SigningKey::from_bytes(&seed))
    }

    fn from_signing_key(signing_key: SigningKey) -> Self {
        let raw_pub = signing_key.verifying_key().to_bytes();
        let device_id = derive_device_id(&raw_pub);
        let public_key_b64url = URL_SAFE_NO_PAD.encode(raw_pub);
        Self {
            signing_key,
            device_id,
            public_key_b64url,
        }
    }

    /// Lowercase hex SHA-256 `deviceId`.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Unpadded base64url encoding of the 32-byte raw Ed25519 public key.
    pub fn public_key_b64url(&self) -> &str {
        &self.public_key_b64url
    }

    /// Unpadded base64url encoding of the 32-byte private key seed (handle with care; never log).
    pub(crate) fn private_seed_b64url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.signing_key.to_bytes())
    }

    /// Sign an OpenClaw v3 `connect.challenge` payload and return the wire `device` object.
    pub fn sign_challenge(
        &self,
        params: &DeviceAuthPayloadV3<'_>,
    ) -> Result<SignedDeviceChallenge, ClawZeroError> {
        if params.device_id != self.device_id {
            return Err(ClawZeroError::Crypto(
                "signing payload device_id does not match loaded identity".to_string(),
            ));
        }
        if params.nonce.trim().is_empty() {
            return Err(ClawZeroError::Crypto(
                "connect.challenge nonce must not be empty".to_string(),
            ));
        }

        let signing_string = params.build_signing_string();
        let signature: Signature = self.signing_key.sign(signing_string.as_bytes());
        let signature_b64url = URL_SAFE_NO_PAD.encode(signature.to_bytes());

        Ok(SignedDeviceChallenge {
            id: self.device_id.clone(),
            public_key: self.public_key_b64url.clone(),
            signature: signature_b64url,
            signed_at: params.signed_at_ms,
            nonce: params.nonce.to_string(),
        })
    }
}

/// Verify an unpadded base64url Ed25519 signature over `payload` against a base64url raw public key.
pub fn verify_challenge_signature(
    public_key_b64url: &str,
    payload: &str,
    signature_b64url: &str,
) -> bool {
    let Ok(pub_bytes) = URL_SAFE_NO_PAD.decode(public_key_b64url) else {
        return false;
    };
    let Ok(pub_arr): Result<[u8; 32], _> = pub_bytes.try_into() else {
        return false;
    };
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pub_arr) else {
        return false;
    };

    let Ok(sig_bytes) = URL_SAFE_NO_PAD.decode(signature_b64url) else {
        return false;
    };
    let Ok(sig_arr): Result<[u8; 64], _> = sig_bytes.try_into() else {
        return false;
    };
    let signature = Signature::from_bytes(&sig_arr);
    verifying_key.verify(payload.as_bytes(), &signature).is_ok()
}

/// Post-approval Gateway `deviceToken` and granted role/scopes returned in `hello-ok.auth`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceGrant {
    pub device_token: String,
    pub role: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issued_at_ms: Option<u64>,
}

impl fmt::Debug for DeviceGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceGrant")
            .field("device_token", &"[REDACTED]")
            .field("role", &self.role)
            .field("scopes", &self.scopes)
            .field("issued_at_ms", &self.issued_at_ms)
            .finish()
    }
}

/// Persisted on-disk credential store (`0600` on Unix) containing the Ed25519 identity,
/// configured Gateway endpoint, optional TLS pin, and post-approval `deviceToken`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStore {
    pub version: u32,
    pub device_id: String,
    pub public_key: String,
    private_key_seed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<DeviceGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_device_token: Option<String>,
}

impl fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialStore")
            .field("version", &self.version)
            .field("device_id", &self.device_id)
            .field("public_key", &self.public_key)
            .field("private_key_seed", &"[REDACTED]")
            .field("gateway_url", &self.gateway_url)
            .field("tls_fingerprint", &self.tls_fingerprint)
            .field("grant", &self.grant)
            .field(
                "operator_device_token",
                &self.operator_device_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl CredentialStore {
    /// Resolve the default credential store path from environment variables.
    ///
    /// Precedence:
    /// 1. `CLAWZERO_CREDENTIALS_PATH`
    /// 2. `STATE_DIRECTORY/credentials.json` (systemd `StateDirectory=clawzero`, mode `0700`)
    /// 3. `CONFIGURATION_DIRECTORY/credentials.json` (systemd `ConfigurationDirectory=clawzero`)
    /// 4. `XDG_CONFIG_HOME/clawzero/credentials.json`
    /// 5. `HOME/.config/clawzero/credentials.json` (or `USERPROFILE` on Windows)
    /// 6. Fallback (`/var/lib/clawzero/credentials.json` on Linux, `./clawzero-credentials.json` elsewhere)
    pub fn default_path() -> PathBuf {
        if let Ok(path) = std::env::var(CREDENTIALS_PATH_ENV) {
            if !path.trim().is_empty() {
                return PathBuf::from(path);
            }
        }
        if let Ok(dir) = std::env::var("STATE_DIRECTORY") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir).join("credentials.json");
            }
        }
        if let Ok(dir) = std::env::var("CONFIGURATION_DIRECTORY") {
            if !dir.trim().is_empty() {
                return PathBuf::from(dir).join("credentials.json");
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("clawzero").join("credentials.json");
            }
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".config")
                    .join("clawzero")
                    .join("credentials.json");
            }
        }
        #[cfg(target_os = "linux")]
        {
            PathBuf::from("/var/lib/clawzero/credentials.json")
        }
        #[cfg(not(target_os = "linux"))]
        {
            PathBuf::from("clawzero-credentials.json")
        }
    }

    /// Create a fresh store from an existing [`DeviceIdentity`].
    pub fn from_identity(identity: &DeviceIdentity) -> Self {
        Self {
            version: CREDENTIAL_STORE_SCHEMA_VERSION,
            device_id: identity.device_id().to_string(),
            public_key: identity.public_key_b64url().to_string(),
            private_key_seed: identity.private_seed_b64url(),
            gateway_url: None,
            tls_fingerprint: None,
            grant: None,
            operator_device_token: None,
        }
    }

    /// Load an existing credential store from `path`, or generate and atomically persist a new one.
    pub fn load_or_create(path: &Path) -> Result<Self, ClawZeroError> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let store: Self = serde_json::from_str(&raw).map_err(|e| {
                    ClawZeroError::Crypto(format!(
                        "failed to parse credential store {}: {e}",
                        path.display()
                    ))
                })?;
                // Validate that stored seed, public key, and deviceId are consistent.
                let identity = store.identity()?;
                if identity.device_id() != store.device_id
                    || identity.public_key_b64url() != store.public_key
                {
                    return Err(ClawZeroError::Crypto(
                        "stored device_id/public_key does not match private key seed".to_string(),
                    ));
                }
                Ok(store)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let identity = DeviceIdentity::generate();
                let store = Self::from_identity(&identity);
                store.save_atomic(path)?;
                Ok(store)
            }
            Err(err) => Err(ClawZeroError::Io(err)),
        }
    }

    /// Reconstruct the [`DeviceIdentity`] from the stored private seed.
    pub fn identity(&self) -> Result<DeviceIdentity, ClawZeroError> {
        let seed_bytes = URL_SAFE_NO_PAD
            .decode(&self.private_key_seed)
            .map_err(|e| {
                ClawZeroError::Crypto(format!("invalid private key seed encoding: {e}"))
            })?;
        let seed: [u8; 32] = seed_bytes.try_into().map_err(|_| {
            ClawZeroError::Crypto("private key seed must be exactly 32 bytes".to_string())
        })?;
        Ok(DeviceIdentity::from_seed(seed))
    }

    /// Atomically persist the credential store with strict `0600` Unix permissions.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ClawZeroError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        if !parent.exists() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
            }
        }

        let seq = CRED_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("credentials.json");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| ClawZeroError::Crypto(format!("failed to serialize credentials: {e}")))?;

        let write_result = (|| -> Result<(), ClawZeroError> {
            let mut file = open_private_file(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

#[cfg(unix)]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_file(path: &Path) -> Result<File, std::io::Error> {
    use std::fs::OpenOptions;

    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keypair_generation_and_reload_persistence() {
        let dir = std::env::temp_dir().join(format!(
            "clawzero-cred-test-{}-{}",
            std::process::id(),
            CRED_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("credentials.json");

        let mut store = CredentialStore::load_or_create(&path).expect("create credential store");
        assert_eq!(store.device_id.len(), 64);
        assert!(store.device_id.chars().all(|c| c.is_ascii_hexdigit()));

        store.gateway_url = Some("wss://gateway.example.ts.net".to_string());
        store.grant = Some(DeviceGrant {
            device_token: "super-secret-device-token".to_string(),
            role: "node".to_string(),
            scopes: vec!["node.invoke".to_string()],
            issued_at_ms: Some(1_737_264_000_000),
        });
        store.save_atomic(&path).expect("persist grant");

        let reloaded = CredentialStore::load_or_create(&path).expect("reload credential store");
        assert_eq!(reloaded, store);
        assert_eq!(
            reloaded
                .identity()
                .expect("reconstruct identity")
                .device_id(),
            store.device_id
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Verify Debug output redacts private seed and device token.
        let dbg_out = format!("{reloaded:?}");
        assert!(!dbg_out.contains("super-secret-device-token"));
        assert!(!dbg_out.contains(&reloaded.private_key_seed));
        assert!(dbg_out.contains("[REDACTED]"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deterministic_rfc8032_seed_and_v3_challenge_signing_vector() {
        // RFC 8032 §7.1 Test Vector 1 private seed:
        let seed: [u8; 32] = [
            0x9d, 0x61, 0xb1, 0x9d, 0xef, 0xfd, 0x5a, 0x60, 0xba, 0x84, 0x4a, 0xf4, 0x92, 0xec,
            0x2c, 0xc4, 0x44, 0x49, 0xc5, 0x69, 0x7b, 0x32, 0x69, 0x19, 0x70, 0x3b, 0xac, 0x03,
            0x1c, 0xae, 0x7f, 0x60,
        ];
        // Known RFC 8032 public key for Vector 1:
        let expected_pub: [u8; 32] = [
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
            0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
            0xf7, 0x07, 0x51, 0x1a,
        ];

        let identity = DeviceIdentity::from_seed(seed);
        assert_eq!(
            identity.public_key_b64url(),
            URL_SAFE_NO_PAD.encode(expected_pub)
        );
        assert_eq!(identity.device_id(), derive_device_id(&expected_pub));

        let payload = DeviceAuthPayloadV3 {
            device_id: identity.device_id(),
            client_id: "clawzero",
            client_mode: "node",
            role: "node",
            scopes: &["node.invoke", "device.status"],
            signed_at_ms: 1_737_264_000_000,
            token: Some("bootstrap-tok-123"),
            nonce: "srv-nonce-xyz",
            platform: Some("  Linux "),
            device_family: Some("CardputerZero"),
        };

        let expected_signing_str = format!(
            "v3|{}|clawzero|node|node|node.invoke,device.status|1737264000000|bootstrap-tok-123|srv-nonce-xyz|linux|cardputerzero",
            identity.device_id()
        );
        assert_eq!(payload.build_signing_string(), expected_signing_str);

        // Verify Debug redacts token on signing payload.
        let payload_dbg = format!("{payload:?}");
        assert!(!payload_dbg.contains("bootstrap-tok-123"));
        assert!(payload_dbg.contains("[REDACTED]"));

        let signed = identity
            .sign_challenge(&payload)
            .expect("sign v3 challenge");
        assert_eq!(signed.id, identity.device_id());
        assert_eq!(signed.signed_at, 1_737_264_000_000);
        assert_eq!(signed.nonce, "srv-nonce-xyz");
        assert!(verify_challenge_signature(
            &signed.public_key,
            &expected_signing_str,
            &signed.signature
        ));

        // Tampered payload must fail verification.
        assert!(!verify_challenge_signature(
            &signed.public_key,
            &format!("{expected_signing_str}x"),
            &signed.signature
        ));
    }
}
