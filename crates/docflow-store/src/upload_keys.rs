//! Which document each client's `Idempotency-Key` belongs to (ADR 0009).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use docflow_core::DocumentId;
use sqlx::{PgPool, Row};
use thiserror::Error;

use crate::BoxError;
use crate::blob::ContentHash;

/// A client's key, hashed. Clients put anything in these, such as a customer
/// reference, and nothing here needs to read it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UploadKey(String);

impl UploadKey {
    #[must_use]
    pub fn of(key: &str) -> Self {
        Self(ContentHash::of(key.as_bytes()).to_hex())
    }
}

/// What a key stands for. Set by the first upload that uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub document_id: DocumentId,
    /// Hex SHA-256 of the file, as on `Document::sha256`.
    pub sha256: String,
}

#[derive(Debug, Error)]
#[error("upload keys unavailable: {0}")]
pub struct UploadKeyError(#[source] pub BoxError);

#[async_trait]
pub trait UploadKeys: Send + Sync {
    /// Ties `key` to `claim` if it is new, and returns what it is tied to
    /// either way. Of several first claims at once, all get the same answer.
    ///
    /// A claim says which id to use, not that the document exists: whoever
    /// made it may have stopped before recording anything.
    async fn claim(&self, key: &UploadKey, claim: Claim) -> Result<Claim, UploadKeyError>;
}

#[derive(Debug, Clone)]
pub struct PgUploadKeys {
    pool: PgPool,
}

impl PgUploadKeys {
    /// Uses the event store's database, whose migrations create the table.
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl UploadKeys for PgUploadKeys {
    async fn claim(&self, key: &UploadKey, claim: Claim) -> Result<Claim, UploadKeyError> {
        let backend = |error: sqlx::Error| UploadKeyError(error.into());
        // Waits for a concurrent insert of the same key to commit, so the row
        // is there for the select below.
        sqlx::query(
            "INSERT INTO upload_keys (key_hash, document_id, sha256) VALUES ($1, $2, $3) \
             ON CONFLICT (key_hash) DO NOTHING",
        )
        .bind(&key.0)
        .bind(claim.document_id.as_uuid())
        .bind(&claim.sha256)
        .execute(&self.pool)
        .await
        .map_err(backend)?;
        let row = sqlx::query("SELECT document_id, sha256 FROM upload_keys WHERE key_hash = $1")
            .bind(&key.0)
            .fetch_one(&self.pool)
            .await
            .map_err(backend)?;
        Ok(Claim {
            document_id: DocumentId::from_uuid(row.try_get("document_id").map_err(backend)?),
            sha256: row.try_get("sha256").map_err(backend)?,
        })
    }
}

/// For tests, like the other in-memory stores.
#[derive(Debug, Default)]
pub struct InMemoryUploadKeys {
    claims: Mutex<HashMap<UploadKey, Claim>>,
}

#[async_trait]
impl UploadKeys for InMemoryUploadKeys {
    async fn claim(&self, key: &UploadKey, claim: Claim) -> Result<Claim, UploadKeyError> {
        let mut claims = self.claims.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(claims.entry(key.clone()).or_insert(claim).clone())
    }
}
