//! The VLM client against a mock OpenAI-compatible server.

use std::time::Duration;

use docflow_core::{DocumentKind, FieldValue};
use docflow_extract::{ExtractError, Extractor, PageImage, VlmConfig, VlmExtractor};
use docflow_telemetry::testing::{Capture, attribute, integer};
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const MODEL_OUTPUT: &str =
    include_str!("../../../fixtures/model-outputs/specimen-receipt-001.json");

fn page() -> PageImage {
    PageImage::new(&include_bytes!("../../../fixtures/receipts/specimen-receipt-001.png")[..])
        .unwrap()
}

fn extractor(server: &MockServer) -> VlmExtractor {
    let mut config = VlmConfig::new(&format!("{}/v1", server.uri()), "specimen-vlm");
    config.api_key = Some("test-key".into());
    config.timeout = Duration::from_millis(500);
    VlmExtractor::new(config).unwrap()
}

/// A chat completion whose message content is `content`.
fn completion(content: &str, finish_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "specimen-vlm-2026-12",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": finish_reason,
        }],
        "usage": {"prompt_tokens": 900, "completion_tokens": 700, "total_tokens": 1600},
    }))
}

async fn serve(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn extracts_a_receipt_and_types_its_values() {
    let server = serve(completion(MODEL_OUTPUT, "stop")).await;

    let extraction = extractor(&server)
        .extract(&page(), Some(DocumentKind::Receipt))
        .await
        .unwrap();

    assert_eq!(extraction.kind, DocumentKind::Receipt);
    assert_eq!(extraction.model, "specimen-vlm-2026-12");
    let total = extraction
        .fields
        .iter()
        .find(|f| f.name == "total")
        .unwrap();
    assert_eq!(
        total.value,
        FieldValue::Money {
            amount_minor: 1230,
            currency: "GBP".into()
        }
    );
    assert_eq!(total.raw_text, "£ 12.30");
    assert_eq!(total.evidence.len(), 1);
}

#[tokio::test]
async fn sends_the_image_the_schema_and_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer test-key"))
        .respond_with(completion(MODEL_OUTPUT, "stop"))
        .expect(1)
        .mount(&server)
        .await;

    extractor(&server)
        .extract(&page(), Some(DocumentKind::Receipt))
        .await
        .unwrap();

    let requests: Vec<Request> = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["model"], "specimen-vlm");
    let image = body["messages"][1]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap();
    assert!(image.starts_with("data:image/png;base64,iVBORw0KGgo"));
    let format = &body["response_format"];
    assert_eq!(format["type"], "json_schema");
    assert_eq!(
        format["json_schema"]["schema"]["properties"]["kind"]["const"],
        "receipt"
    );
}

#[tokio::test]
async fn output_that_is_not_json_is_a_retryable_malformed_error() {
    let server = serve(completion("Sure! Here is the receipt: {", "stop")).await;

    let error = extractor(&server).extract(&page(), None).await.unwrap_err();

    assert!(
        matches!(error, ExtractError::MalformedOutput { .. }),
        "{error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn output_cut_off_at_the_token_limit_is_malformed() {
    let server = serve(completion(
        r#"{"kind":"unknown","confidence":0.4}"#,
        "length",
    ))
    .await;

    let error = extractor(&server).extract(&page(), None).await.unwrap_err();

    let ExtractError::MalformedOutput { reason, .. } = &error else {
        panic!("expected malformed output, got {error:?}");
    };
    assert!(reason.contains("max_tokens"), "{reason}");
}

#[tokio::test]
async fn values_that_break_the_schema_are_retryable_violations() {
    let bad_date = MODEL_OUTPUT.replace("\"2026-12-19\"", "\"2026-13-45\"");
    let server = serve(completion(&bad_date, "stop")).await;

    let error = extractor(&server).extract(&page(), None).await.unwrap_err();

    let ExtractError::SchemaViolation { reason, raw } = &error else {
        panic!("expected a schema violation, got {error:?}");
    };
    assert!(reason.starts_with("date:"), "{reason}");
    assert!(raw.contains("2026-13-45"));
    assert!(error.is_retryable());
}

#[tokio::test]
async fn a_slow_server_times_out() {
    let slow = completion(MODEL_OUTPUT, "stop").set_delay(Duration::from_secs(5));
    let server = serve(slow).await;

    let error = extractor(&server).extract(&page(), None).await.unwrap_err();

    assert!(matches!(error, ExtractError::Timeout(_)), "{error:?}");
    assert!(error.is_retryable());
}

#[tokio::test]
async fn server_errors_keep_their_status() {
    let server = serve(ResponseTemplate::new(503).set_body_string("model loading")).await;

    let error = extractor(&server).extract(&page(), None).await.unwrap_err();

    assert!(
        matches!(&error, ExtractError::Http { status: 503, body } if body == "model loading"),
        "{error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable() {
    // A port that was free a moment ago. Dropping a `MockServer` doesn't
    // work here: wiremock returns it to a pool and keeps it listening.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = VlmConfig::new(&format!("http://127.0.0.1:{port}/v1"), "specimen-vlm");
    let extractor = VlmExtractor::new(config).unwrap();

    let error = extractor.extract(&page(), None).await.unwrap_err();

    assert!(matches!(error, ExtractError::Unavailable(_)), "{error:?}");
    assert!(error.is_retryable());
}

#[tokio::test]
async fn a_model_call_is_traced_with_its_tokens_but_not_its_content() {
    let capture = Capture::start();
    let server = serve(completion(MODEL_OUTPUT, "stop")).await;

    extractor(&server).extract(&page(), None).await.unwrap();

    let span = capture.span("chat specimen-vlm");
    let get = |key| attribute(&span, key);
    assert_eq!(get("gen_ai.operation.name").as_deref(), Some("chat"));
    assert_eq!(get("gen_ai.request.model").as_deref(), Some("specimen-vlm"));
    assert_eq!(
        get("gen_ai.response.model").as_deref(),
        Some("specimen-vlm-2026-12")
    );
    assert_eq!(integer(&span, "gen_ai.usage.input_tokens"), Some(900));
    assert_eq!(integer(&span, "gen_ai.usage.output_tokens"), Some(700));
    assert_eq!(get("error.type"), None);
    let everything = format!("{span:?}");
    assert!(!everything.contains("LANTERN"), "{everything}");
}

#[tokio::test]
async fn a_rejected_answer_is_traced_as_an_error_with_its_tokens() {
    let capture = Capture::start();
    let server = serve(completion("LANTERN, not JSON", "stop")).await;

    extractor(&server).extract(&page(), None).await.unwrap_err();

    let span = capture.span("chat specimen-vlm");
    let get = |key| attribute(&span, key);
    assert_eq!(get("error.type").as_deref(), Some("malformed_output"));
    assert_eq!(integer(&span, "gen_ai.usage.output_tokens"), Some(700));
    // The rejected output is logged for debugging, but never exported.
    let everything = format!("{span:?}");
    assert!(!everything.contains("LANTERN"), "{everything}");
}
