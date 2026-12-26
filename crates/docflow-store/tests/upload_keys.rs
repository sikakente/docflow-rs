//! Upload keys against a real Postgres. Ignored by default, like
//! `postgres.rs`, and run the same way.

use docflow_core::DocumentId;
use docflow_store::{Claim, PgEventStore, PgUploadKeys, UploadKey, UploadKeys};

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn the_first_claim_on_an_upload_key_wins() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for this test");
    let store = PgEventStore::connect(&url).await.unwrap();
    store.migrate().await.unwrap();
    let keys = PgUploadKeys::new(store.pool().clone());
    let key = UploadKey::of(&DocumentId::new().to_string());
    let claim = |sha256: &str| Claim {
        document_id: DocumentId::new(),
        sha256: sha256.into(),
    };

    // Two at once: whichever lands first, both are told the same.
    let (a, b) = tokio::join!(keys.claim(&key, claim("aa")), keys.claim(&key, claim("bb")));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a, b);

    assert_eq!(keys.claim(&key, claim("cc")).await.unwrap(), a);
    let other = UploadKey::of(&DocumentId::new().to_string());
    assert_eq!(keys.claim(&other, claim("cc")).await.unwrap().sha256, "cc");
}
