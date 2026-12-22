use thiserror::Error;

/// Shared error type across ClawZero crates.
#[derive(Debug, Error)]
pub enum ClawZeroError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("ipc error: {0}")]
    Ipc(String),

    #[error("crypto/identity error: {0}")]
    Crypto(String),

    #[error("transport security error: {0}")]
    Transport(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("capability '{0}' is disabled")]
    CapabilityDisabled(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}
