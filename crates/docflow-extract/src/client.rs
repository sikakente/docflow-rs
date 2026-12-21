//! An [`Extractor`] backed by an OpenAI-compatible chat completions API.
//!
//! Written against vLLM, which constrains generation to a JSON schema when
//! the request carries `response_format: {type: json_schema}` (guided
//! decoding). The same request works with other servers that implement
//! structured outputs, so a hosted model can stand in without code changes.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use docflow_core::{DocumentKind, MediaType};
use docflow_telemetry::record_error;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::field::Empty;
use tracing::{Instrument, Span};

use crate::config::{ConfigError, VlmConfig};
use crate::error::ExtractError;
use crate::extractor::{Extraction, Extractor, PageImage};
use crate::schema;

#[derive(Debug, Clone)]
pub struct VlmExtractor {
    http: reqwest::Client,
    config: VlmConfig,
    endpoint: String,
}

impl VlmExtractor {
    pub fn new(config: VlmConfig) -> Result<Self, ConfigError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|error| ConfigError {
                key: "VLM_BASE_URL",
                reason: format!("could not build the HTTP client: {error}"),
            })?;
        let endpoint = format!("{}/chat/completions", config.base_url);
        Ok(Self {
            http,
            config,
            endpoint,
        })
    }

    fn request_body(&self, page: &PageImage, hint: Option<DocumentKind>, schema: &Value) -> Value {
        let mime = match page.media_type() {
            MediaType::Jpeg => "image/jpeg",
            // `PageImage` only holds PNG or JPEG.
            MediaType::Png | MediaType::Pdf => "image/png",
        };
        let image_url = format!("data:{mime};base64,{}", STANDARD.encode(page.bytes()));
        json!({
            "model": self.config.model,
            "messages": [
                {"role": "system", "content": schema::SYSTEM_PROMPT},
                {"role": "user", "content": [
                    {"type": "text", "text": schema::user_prompt(hint, schema)},
                    {"type": "image_url", "image_url": {"url": image_url}},
                ]},
            ],
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "docflow_page", "schema": schema, "strict": true},
            },
            // Extraction wants the most likely reading, not variety.
            "temperature": 0.0,
            "max_tokens": self.config.max_tokens,
        })
    }

    fn transport_error(&self, error: reqwest::Error) -> ExtractError {
        if error.is_timeout() {
            ExtractError::Timeout(self.config.timeout)
        } else {
            // The URL is dropped so a query string never reaches logs or events.
            let error = error.without_url();
            let mut reason = error.to_string();
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                reason.push_str(": ");
                reason.push_str(&cause.to_string());
                source = cause.source();
            }
            ExtractError::Unavailable(reason)
        }
    }
}

#[derive(Debug, Deserialize)]
struct ChatCompletion {
    #[serde(default)]
    model: String,
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

/// Signed because the tracing bridge exports unsigned integers as strings,
/// which a dashboard can't add up.
#[derive(Debug, Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: i64,
    #[serde(default)]
    completion_tokens: i64,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Message {
    content: Option<String>,
}

#[async_trait]
impl Extractor for VlmExtractor {
    async fn extract(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        let span = self.span();
        let result = self.call(page, hint).instrument(span.clone()).await;
        if let Err(error) = &result {
            record_error(&span, &error.error_type());
        }
        result
    }
}

impl VlmExtractor {
    /// One span per model call, named and labelled by OpenTelemetry's GenAI
    /// semantic conventions so LLM dashboards understand it. The page and the
    /// answer are left out: they are document content.
    fn span(&self) -> Span {
        tracing::info_span!(
            "chat",
            otel.name = format!("chat {}", self.config.model),
            otel.kind = "client",
            otel.status_code = Empty,
            "error.type" = Empty,
            gen_ai.operation.name = "chat",
            // The server this client is written for. Any OpenAI-compatible
            // one can stand in, and the client can't tell.
            gen_ai.provider.name = "vllm",
            gen_ai.request.model = %self.config.model,
            gen_ai.request.max_tokens = i64::from(self.config.max_tokens),
            gen_ai.response.model = Empty,
            gen_ai.usage.input_tokens = Empty,
            gen_ai.usage.output_tokens = Empty,
        )
    }

    async fn call(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        let schema = schema::for_hint(hint)?;
        let mut request = self
            .http
            .post(&self.endpoint)
            .json(&self.request_body(page, hint, &schema));
        if let Some(key) = &self.config.api_key {
            request = request.bearer_auth(key);
        }

        let response = request.send().await.map_err(|e| self.transport_error(e))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| self.transport_error(e))?;
        if !status.is_success() {
            return Err(ExtractError::http(status.as_u16(), &body));
        }

        let malformed = |reason: String| ExtractError::MalformedOutput {
            reason,
            raw: body.clone(),
        };
        let completion: ChatCompletion = serde_json::from_str(&body)
            .map_err(|error| malformed(format!("not a chat completion: {error}")))?;
        // Recorded before the answer is checked: a rejected answer costs the
        // same tokens as a good one.
        let span = Span::current();
        span.record("gen_ai.response.model", &completion.model);
        if let Some(usage) = &completion.usage {
            span.record("gen_ai.usage.input_tokens", usage.prompt_tokens);
            span.record("gen_ai.usage.output_tokens", usage.completion_tokens);
        }
        let choice = completion
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| malformed("the completion has no choices".into()))?;
        // A cut-off answer may still parse if it stops between items, and
        // would silently drop the rest of the page.
        if choice.finish_reason.as_deref() == Some("length") {
            return Err(malformed(format!(
                "output stopped at max_tokens ({})",
                self.config.max_tokens
            )));
        }
        let content = choice
            .message
            .content
            .ok_or_else(|| malformed("the completion has no content".into()))?;
        let model = if completion.model.is_empty() {
            self.config.model.clone()
        } else {
            completion.model
        };
        let extraction = schema::parse_page(&content, hint, model)?;
        tracing::debug!(kind = ?extraction.kind, fields = extraction.fields.len(), "page extracted");
        Ok(extraction)
    }
}
