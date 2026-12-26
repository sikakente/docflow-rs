//! Uploads repeated with the same `Idempotency-Key`.

use super::*;

fn keyed(key: &str, bytes: &[u8]) -> Request<Body> {
    let mut request = upload_request("file", None, bytes);
    let key = key.parse().unwrap();
    request.headers_mut().insert("idempotency-key", key);
    request
}

fn id_of(reply: &Reply) -> DocumentId {
    assert_eq!(reply.status, StatusCode::ACCEPTED, "{:?}", reply.body);
    reply.body["id"].as_str().unwrap().parse().unwrap()
}

/// The harness's stores behind one set of keys, with `processing` and `blobs`
/// swapped in, so a test can have a first attempt fail and a second succeed.
struct Repeats {
    harness: Harness,
    state: AppState,
}

impl Repeats {
    fn new() -> Self {
        let harness = Harness::new();
        let (events, blobs) = (harness.events.clone(), harness.blobs.clone());
        let state = state(events, blobs, 1024, harness.starts.clone());
        Self { harness, state }
    }

    fn app(&self) -> Router {
        app(self.state.clone())
    }

    fn refusing(&self) -> Router {
        app(AppState {
            processing: Arc::new(Starts {
                refuse: true,
                ..Starts::default()
            }),
            ..self.state.clone()
        })
    }

    fn started(&self) -> Vec<DocumentId> {
        self.harness.starts.ids.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn a_key_names_one_document_however_often_it_is_sent() {
    let repeats = Repeats::new();
    let (a, b) = tokio::join!(
        send(repeats.app(), keyed("order-7", PNG)),
        send(repeats.app(), keyed("order-7", PNG)),
    );
    let id = id_of(&a);
    assert_eq!(id_of(&b), id);
    assert_eq!(repeats.harness.events.load(id).await.unwrap().len(), 1);

    let other = send(repeats.app(), keyed("order-8", PNG)).await;
    assert_ne!(id_of(&other), id);
}

#[tokio::test]
async fn a_key_is_refused_for_a_different_file() {
    let repeats = Repeats::new();
    let first = id_of(&send(repeats.app(), keyed("order-7", PNG)).await);
    let reply = send(repeats.app(), keyed("order-7", PDF)).await;
    assert_problem(&reply, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(repeats.harness.blobs.len(), 1);
    assert_eq!(repeats.started(), [first]);
}

#[tokio::test]
async fn unusable_keys_are_refused() {
    let app = Repeats::new().app();
    let mut twice = keyed("a", PNG);
    twice
        .headers_mut()
        .append("idempotency-key", "b".parse().unwrap());
    for request in [keyed("", PNG), keyed(&"a".repeat(256), PNG), twice] {
        let reply = send(app.clone(), request).await;
        assert_problem(&reply, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn repeating_an_upload_that_was_not_stored_stores_it() {
    let repeats = Repeats::new();
    let broken = app(AppState {
        blobs: Arc::new(Down),
        ..repeats.state.clone()
    });
    let failed = send(broken, keyed("order-7", PNG)).await;
    assert_problem(&failed, StatusCode::SERVICE_UNAVAILABLE);

    let id = id_of(&send(repeats.app(), keyed("order-7", PNG)).await);
    assert_eq!(repeats.harness.events.load(id).await.unwrap().len(), 1);
    assert_eq!(repeats.started(), [id]);
}

#[tokio::test]
async fn repeating_an_upload_that_did_not_start_starts_it() {
    let repeats = Repeats::new();
    // Failing twice must not look like success the second time.
    for _ in 0..2 {
        let reply = send(repeats.refusing(), keyed("order-7", PNG)).await;
        assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);
    }
    let id = id_of(&send(repeats.app(), keyed("order-7", PNG)).await);
    assert_eq!(repeats.started(), [id]);
}

#[tokio::test]
async fn repeating_an_upload_the_worker_has_seen_changes_nothing() {
    let repeats = Repeats::new();
    let id = id_of(&send(repeats.app(), keyed("order-7", PNG)).await);
    let gave_up = DocumentEvent::ProcessingFailed {
        stage: Stage::Extraction,
        reason: "SPECIMEN".into(),
        retryable: false,
    };
    repeats
        .harness
        .events
        .append(id, 1, &[gave_up])
        .await
        .unwrap();

    assert_eq!(id_of(&send(repeats.app(), keyed("order-7", PNG)).await), id);
    assert_eq!(repeats.started(), [id]);
    assert_eq!(repeats.harness.events.load(id).await.unwrap().len(), 2);
}
