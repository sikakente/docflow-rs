//! An id for every request: in the `x-request-id` response header, in problem
//! bodies, and on every log line and span of the request. Someone reporting
//! an error can quote it, and the logs behind it can be found.

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use uuid::Uuid;

use crate::problem::Problem;

pub const HEADER: &str = "x-request-id";

/// Longest id accepted from a caller.
const MAX_CHARS: usize = 128;

#[derive(Debug, Clone)]
pub struct RequestId(HeaderValue);

impl RequestId {
    /// Keeps the id a gateway or client already gave the request, so one id
    /// follows it through every service. It ends up in logs and responses, so
    /// anything but a short, plain token is replaced rather than cleaned up.
    fn of(headers: &HeaderMap) -> Self {
        let plain = |id: &&HeaderValue| {
            (1..=MAX_CHARS).contains(&id.len())
                && id
                    .as_bytes()
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(c))
        };
        let given = headers.get(HEADER).filter(plain).cloned();
        Self(given.unwrap_or_else(|| {
            HeaderValue::from_str(&Uuid::now_v7().to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("unknown"))
        }))
    }

    /// Always visible ASCII, so this never falls back in practice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.to_str().unwrap_or_default()
    }
}

/// Middleware, outermost, so that every response gets an id.
pub async fn assign(mut request: Request, next: Next) -> Response {
    let id = RequestId::of(request.headers());
    request.extensions_mut().insert(id.clone());
    let mut response = next.run(request).await;
    if let Some(problem) = response.extensions_mut().remove::<Problem>() {
        problem.name_request(&mut response, id.as_str());
    }
    response.headers_mut().insert(HEADER, id.0);
    response
}
