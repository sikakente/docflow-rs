//! The Restate service that exposes the workflow.

use std::sync::Arc;

use docflow_core::DocumentId;
use restate_sdk::prelude::{Context, HandlerError, Json, TerminalError, service};

use crate::journal::StepError;
use crate::process::{Processor, Summary, process};

/// Restate's name for the service. The API starts invocations at
/// `{ingress}/DocumentProcessor/process_document/send`.
pub const SERVICE_NAME: &str = "DocumentProcessor";

pub struct DocumentProcessor {
    processor: Arc<Processor>,
}

impl DocumentProcessor {
    #[must_use]
    pub fn new(processor: Processor) -> Self {
        Self {
            processor: Arc::new(processor),
        }
    }
}

#[service]
impl DocumentProcessor {
    /// Processes the document whose id is the request body (a JSON string).
    ///
    /// The API sends the document id as the idempotency key too, so a
    /// repeated start within Restate's retention window attaches to the same
    /// invocation instead of starting a second one.
    #[handler]
    async fn process_document(
        &self,
        ctx: Context<'_>,
        document_id: String,
    ) -> Result<Json<Summary>, HandlerError> {
        let id: DocumentId = document_id
            .parse()
            .map_err(|_| TerminalError::new(format!("`{document_id}` is not a document id")))?;
        match process(&ctx, self.processor.clone(), id).await {
            Ok(summary) => Ok(Json(summary)),
            Err(StepError::Terminal(reason)) => Err(TerminalError::new(reason).into()),
            Err(StepError::Transient(reason)) => Err(HandlerError::from(reason)),
        }
    }
}
