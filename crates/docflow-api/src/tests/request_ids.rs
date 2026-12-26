//! Request ids, and that every error is problem+json.

use super::*;

fn with_id(path: &str, id: &str) -> Request<Body> {
    let mut request = get(path);
    let id = id.parse().unwrap();
    request.headers_mut().insert("x-request-id", id);
    request
}

#[tokio::test]
async fn every_response_has_an_id_and_problems_repeat_it() {
    let app = Harness::new().app();
    let ok = send(app.clone(), get("/healthz")).await;
    assert_eq!(ok.headers["x-request-id"].len(), 36);

    let missing = send(app, get("/documents/not-a-uuid")).await;
    assert_problem(&missing, StatusCode::BAD_REQUEST);
    let id = missing.headers["x-request-id"].to_str().unwrap();
    assert_eq!(missing.body["request_id"], id);
    assert_ne!(ok.headers["x-request-id"], id);
}

#[tokio::test]
async fn a_callers_id_is_kept_only_if_it_is_a_plain_token() {
    let app = Harness::new().app();
    let kept = send(app.clone(), with_id("/nope", "gateway-7f.3_A")).await;
    assert_eq!(kept.body["request_id"], "gateway-7f.3_A");
    assert_eq!(kept.headers["x-request-id"], "gateway-7f.3_A");

    for odd in ["", "two words", "\"quoted\"", &"a".repeat(129)] {
        let reply = send(app.clone(), with_id("/nope", odd)).await;
        assert_ne!(reply.headers["x-request-id"], odd);
        assert_eq!(reply.headers["x-request-id"].len(), 36);
    }
}

#[tokio::test]
async fn a_problems_length_counts_the_id() {
    let response = Harness::new().app().oneshot(get("/nope")).await.unwrap();
    let length = response.headers().get(header::CONTENT_LENGTH).cloned();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(length.unwrap(), body.len().to_string().as_str());
}

#[tokio::test]
async fn the_wrong_method_is_a_problem_that_names_the_right_one() {
    let request = Request::delete("/documents").body(Body::empty()).unwrap();
    let reply = send(Harness::new().app(), request).await;
    assert_problem(&reply, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.headers[header::ALLOW], "POST");
}

#[tokio::test]
async fn the_id_is_on_the_requests_span() {
    let capture = Capture::start();
    let path = format!("/documents/{}", DocumentId::new());
    send(Harness::new().app(), with_id(&path, "gateway-1")).await;
    let span = capture.span("GET /documents/{id}");
    assert_eq!(attribute(&span, "request_id").as_deref(), Some("gateway-1"));
}
