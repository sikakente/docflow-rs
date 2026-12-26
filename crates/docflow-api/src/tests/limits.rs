//! Slow clients, stalled dependencies, full servers and lost connections.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

use super::*;

/// Holds every start until the test opens the gate.
struct Gated {
    starts: Arc<Starts>,
    waiting: Semaphore,
    gate: Semaphore,
}

impl Gated {
    fn new(starts: Arc<Starts>) -> Arc<Self> {
        Arc::new(Self {
            starts,
            waiting: Semaphore::new(0),
            gate: Semaphore::new(0),
        })
    }

    /// Returns once an upload has been recorded and is waiting to start.
    async fn reached(&self) {
        self.waiting.acquire().await.unwrap().forget();
    }
}

#[async_trait]
impl Processing for Gated {
    async fn start(&self, id: DocumentId) -> Result<(), StartError> {
        self.waiting.add_permits(1);
        self.gate.acquire().await.unwrap().forget();
        self.starts.start(id).await
    }
}

/// Accepts connections and never answers.
struct Stalled;

#[async_trait]
impl BlobStore for Stalled {
    async fn put(&self, _: ContentHash, _: Bytes, _: &str) -> Result<PutOutcome, BlobStoreError> {
        std::future::pending().await
    }
    async fn get(&self, _: ContentHash) -> Result<Option<Bytes>, BlobStoreError> {
        std::future::pending().await
    }
    async fn ping(&self) -> Result<(), BlobStoreError> {
        std::future::pending().await
    }
}

fn limited(harness: &Harness, processing: Arc<dyn Processing>, limits: Limits) -> AppState {
    let (events, blobs) = (harness.events.clone(), harness.blobs.clone());
    AppState {
        limits,
        ..state(events, blobs, 1024, processing)
    }
}

#[tokio::test]
async fn an_upload_is_finished_when_the_client_goes_away() {
    let harness = Harness::new();
    let gated = Gated::new(harness.starts.clone());
    let limits = Limits::new(1, Duration::from_secs(5), Duration::from_secs(5));
    let app = app(limited(&harness, gated.clone(), limits));

    // Dropping the request's future is what the server does on a disconnect.
    tokio::select! {
        _ = app.clone().oneshot(upload_request("file", None, PNG)) => panic!("not gated"),
        () = gated.reached() => {}
    }
    // The file is still in memory, so the slot is still taken.
    let full = send(app.clone(), upload_request("file", None, PNG)).await;
    assert_problem(&full, StatusCode::SERVICE_UNAVAILABLE);

    gated.gate.add_permits(2);
    let next = async {
        loop {
            let reply = send(app.clone(), upload_request("file", None, PNG)).await;
            if reply.status == StatusCode::ACCEPTED {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), next)
        .await
        .expect("the slot was never given back");
    assert_eq!(harness.starts.ids.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_full_server_turns_uploads_away_but_still_answers_reads() {
    let harness = Harness::new();
    let gated = Gated::new(harness.starts.clone());
    let limits = Limits::new(1, Duration::from_secs(5), Duration::from_secs(5));
    let app = app(limited(&harness, gated.clone(), limits));

    let first = tokio::spawn(send(app.clone(), upload_request("file", None, PNG)));
    gated.reached().await;

    let second = send(app.clone(), upload_request("file", None, PDF)).await;
    assert_problem(&second, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(second.headers[header::RETRY_AFTER], "1");
    assert_eq!(harness.blobs.len(), 1, "the second file was stored");
    assert_eq!(send(app, get("/readyz")).await.status, StatusCode::OK);

    gated.gate.add_permits(1);
    assert_eq!(first.await.unwrap().status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn a_stalled_dependency_is_a_503_not_a_hang() {
    let harness = Harness::new();
    let limits = Limits::new(1, Duration::from_secs(5), Duration::from_millis(50));
    let app = app(AppState {
        blobs: Arc::new(Stalled),
        ..limited(&harness, harness.starts.clone(), limits)
    });
    for request in [get("/readyz"), upload_request("file", None, PNG)] {
        let reply = tokio::time::timeout(Duration::from_secs(5), send(app.clone(), request))
            .await
            .expect("hung");
        assert_problem(&reply, StatusCode::SERVICE_UNAVAILABLE);
    }
}

/// Over a real socket, because the body has to stop arriving halfway.
#[tokio::test]
async fn a_client_that_stops_sending_loses_its_slot() {
    let harness = Harness::new();
    let limits = Limits::new(1, Duration::from_millis(100), Duration::from_secs(5));
    let app = app(limited(&harness, harness.starts.clone(), limits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, app.clone()).into_future());

    let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
    let partial = format!(
        "POST /documents HTTP/1.1\r\nhost: test\r\ncontent-length: 1000\r\n\
         content-type: multipart/form-data; boundary={BOUNDARY}\r\n\r\n--{BOUNDARY}\r\n"
    );
    client.write_all(partial.as_bytes()).await.unwrap();
    let mut start = [0; 12];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut start))
        .await
        .expect("no answer to a stalled upload")
        .unwrap();
    assert_eq!(&start, b"HTTP/1.1 408");

    let next = send(app, upload_request("file", None, PNG)).await;
    assert_eq!(next.status, StatusCode::ACCEPTED);
}
