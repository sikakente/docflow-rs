//! Creates the `S3_BUCKET` bucket if it is missing. Used by `make up` for the
//! local MinIO; real buckets are provisioned by infrastructure code.

use docflow_store::S3BlobStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bucket = std::env::var("S3_BUCKET").map_err(|_| "S3_BUCKET must be set")?;
    let endpoint = std::env::var("S3_ENDPOINT").ok();
    let store = S3BlobStore::from_env(endpoint.as_deref(), &bucket).await;
    // MinIO takes a moment to accept requests after its container starts.
    for attempt in 1..=10 {
        match store.create_bucket_if_missing().await {
            Ok(()) => {
                println!("bucket {bucket} is ready");
                return Ok(());
            }
            Err(err) if attempt < 10 => {
                eprintln!("waiting for object storage: {err}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("the loop returns on its last attempt")
}
