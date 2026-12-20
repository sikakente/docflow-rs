//! S3-backed blob store. Works with AWS S3 and with MinIO locally.

use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::error::DisplayErrorContext;
use aws_sdk_s3::operation::get_object::GetObjectError;
use aws_sdk_s3::operation::head_object::HeadObjectError;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;

use crate::blob::{BlobStore, BlobStoreError, ContentHash, PutOutcome};

#[derive(Debug, Clone)]
pub struct S3BlobStore {
    client: Client,
    bucket: String,
}

impl S3BlobStore {
    #[must_use]
    pub fn new(client: Client, bucket: impl Into<String>) -> Self {
        Self {
            client,
            bucket: bucket.into(),
        }
    }

    /// Builds a client from the standard AWS environment (credentials, region).
    ///
    /// When `endpoint` is set (MinIO, or any S3-compatible store) the client
    /// uses path-style addressing (`http://host/bucket/key`), because those
    /// stores don't serve a DNS name per bucket.
    pub async fn from_env(endpoint: Option<&str>, bucket: impl Into<String>) -> Self {
        let shared = aws_config::load_from_env().await;
        let mut config = aws_sdk_s3::config::Builder::from(&shared);
        if let Some(endpoint) = endpoint {
            config = config.endpoint_url(endpoint).force_path_style(true);
        }
        Self::new(Client::from_conf(config.build()), bucket)
    }

    /// Creates the bucket if it doesn't exist. For local stacks and tests only:
    /// in a real deployment the bucket is provisioned with its policies by
    /// infrastructure code, and the API should not be able to create buckets.
    pub async fn create_bucket_if_missing(&self) -> Result<(), BlobStoreError> {
        if self.ping().await.is_ok() {
            return Ok(());
        }
        self.client
            .create_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .map(drop)
            .map_err(backend)
    }

    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    #[must_use]
    pub fn bucket(&self) -> &str {
        &self.bucket
    }
}

#[async_trait]
impl BlobStore for S3BlobStore {
    async fn put(
        &self,
        hash: ContentHash,
        bytes: Bytes,
        content_type: &str,
    ) -> Result<PutOutcome, BlobStoreError> {
        let key = hash.object_key();

        // Same key means same bytes, so an existing object is the dedup hit.
        // Two concurrent first uploads may both reach the put below; the second
        // overwrites identical content, which is harmless.
        match self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(&key)
            .send()
            .await
        {
            Ok(_) => return Ok(PutOutcome::AlreadyExists),
            Err(err)
                if err
                    .as_service_error()
                    .is_some_and(HeadObjectError::is_not_found) => {}
            Err(err) => return Err(backend(err)),
        }

        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(&key)
            .content_type(content_type)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(backend)?;
        Ok(PutOutcome::Created)
    }

    async fn get(&self, hash: ContentHash) -> Result<Option<Bytes>, BlobStoreError> {
        let response = match self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(hash.object_key())
            .send()
            .await
        {
            Ok(response) => response,
            Err(err)
                if err
                    .as_service_error()
                    .is_some_and(GetObjectError::is_no_such_key) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(backend(err)),
        };
        let body = response.body.collect().await.map_err(backend)?;
        Ok(Some(body.into_bytes()))
    }

    async fn ping(&self) -> Result<(), BlobStoreError> {
        self.client
            .head_bucket()
            .bucket(&self.bucket)
            .send()
            .await
            .map(drop)
            .map_err(backend)
    }
}

/// AWS errors print as "service error" on their own; the context printer
/// includes the code and message, which is what an operator needs.
fn backend(err: impl std::error::Error + Send + Sync + 'static) -> BlobStoreError {
    BlobStoreError::Backend(DisplayErrorContext(err).to_string().into())
}
