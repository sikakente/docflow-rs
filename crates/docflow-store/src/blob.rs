//! Content-addressed object storage.

use std::fmt::{self, Write as _};

use async_trait::async_trait;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::BoxError;

/// The SHA-256 of a file's bytes. The object key is derived from it, so the
/// same bytes always land on the same key and are stored once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Parses the hex form stored on `Document::sha256`. `None` for anything
    /// that isn't exactly 64 hex digits.
    #[must_use]
    pub fn from_hex(hex: &str) -> Option<Self> {
        // Checked up front: `from_str_radix` alone would accept a `+` sign.
        if hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut bytes = [0_u8; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }

    /// Lowercase hex, as stored on `Document::sha256`.
    #[must_use]
    pub fn to_hex(&self) -> String {
        self.0
            .iter()
            .fold(String::with_capacity(64), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
    }

    /// The object key. The `sha256/` prefix leaves room for other key schemes
    /// (rendered pages, model outputs) in the same bucket.
    #[must_use]
    pub fn object_key(&self) -> String {
        format!("sha256/{}", self.to_hex())
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Whether a put wrote new bytes or found them already stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Created,
    AlreadyExists,
}

#[derive(Debug, Error)]
pub enum BlobStoreError {
    #[error("object storage unavailable: {0}")]
    Backend(#[source] BoxError),
}

/// Stores file bytes under their content hash.
#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Stores `bytes` under `hash.object_key()` unless an object is already
    /// there. Callers compute `hash` from `bytes`; the store trusts it.
    async fn put(
        &self,
        hash: ContentHash,
        bytes: Bytes,
        content_type: &str,
    ) -> Result<PutOutcome, BlobStoreError>;

    /// Reads the bytes stored under `hash`. `None` when there is no such
    /// object, which callers treat as data damage: an `Uploaded` event is only
    /// appended after its bytes are stored.
    async fn get(&self, hash: ContentHash) -> Result<Option<Bytes>, BlobStoreError>;

    /// Checks the bucket is reachable, for readiness probes.
    async fn ping(&self) -> Result<(), BlobStoreError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_matches_a_known_sha256() {
        // SHA-256 of the empty input, from FIPS 180-4 test vectors.
        let hash = ContentHash::of(b"");
        assert_eq!(
            hash.to_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(hash.object_key(), format!("sha256/{hash}"));
    }

    #[test]
    fn hex_round_trips_and_rejects_anything_else() {
        let hash = ContentHash::of(b"SPECIMEN");
        assert_eq!(ContentHash::from_hex(&hash.to_hex()), Some(hash));
        assert_eq!(ContentHash::from_hex("abc"), None);
        assert_eq!(ContentHash::from_hex(&"zz".repeat(32)), None);
        assert_eq!(ContentHash::from_hex(&"é".repeat(32)), None);
        assert_eq!(ContentHash::from_hex(&"+f".repeat(32)), None);
    }
}
