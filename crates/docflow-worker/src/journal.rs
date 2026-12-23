//! Journaled steps, and the Restate implementation of them.
//!
//! The workflow in [`crate::process`] is written against [`Journal`] rather
//! than Restate's `Context` directly. In production the journal is Restate:
//! each step's result is recorded, and after a crash or redeploy the
//! invocation replays recorded results instead of running the step again.
//! In unit tests the journal is a plain loop, so the same workflow code runs
//! without a Restate server.

use std::future::Future;
use std::time::Duration;

use docflow_telemetry::record_error;
use restate_sdk::prelude::{
    Context, ContextSideEffects, ContextTimers, HandlerError, Json, RunFuture, TerminalError,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tracing::field::Empty;
use tracing::{Instrument, Span};

/// Why a step produced no value.
///
/// Model and input failures are not `StepError`s. They are ordinary values
/// that the workflow records as `ProcessingFailed` and retries on its own
/// schedule. `StepError` is for the plumbing around them.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StepError {
    /// Infrastructure trouble, such as the event store being unreachable.
    /// Restate retries the step with its own backoff, up to its own limit.
    /// Nothing is appended: the store may be what is down.
    #[error("{0}")]
    Transient(String),
    /// Retrying cannot help. Ends the invocation as failed.
    #[error("{0}")]
    Terminal(String),
}

impl StepError {
    /// For the `error.type` span attribute.
    pub(crate) const fn error_type(&self) -> &'static str {
        match self {
            Self::Transient(_) => "transient",
            Self::Terminal(_) => "terminal",
        }
    }
}

/// Runs side effects at most once per invocation, as far as callers can tell.
pub trait Journal: Send + Sync {
    /// Runs `step` and records its result under `name`. On replay, returns
    /// the recorded result without running `step`.
    ///
    /// Steps take owned data (`'static`), so they can't borrow from the
    /// workflow and see different values on replay.
    fn step<T, F, Fut>(
        &self,
        name: &'static str,
        step: F,
    ) -> impl Future<Output = Result<T, StepError>> + Send
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, StepError>> + Send + 'static;

    /// Waits durably: a restart during the wait resumes it rather than
    /// starting again.
    fn sleep(&self, duration: Duration) -> impl Future<Output = Result<(), StepError>> + Send;
}

/// Runs one step in a span named after it.
pub(crate) async fn traced<T>(
    parent: &Span,
    name: &'static str,
    step: impl Future<Output = Result<T, StepError>>,
) -> Result<T, StepError> {
    let span = tracing::info_span!(
        parent: parent,
        "step",
        otel.name = name,
        otel.status_code = Empty,
        "error.type" = Empty,
    );
    let result = step.instrument(span.clone()).await;
    if let Err(error) = &result {
        record_error(&span, error.error_type());
    }
    result
}

impl Journal for Context<'_> {
    fn step<T, F, Fut>(
        &self,
        name: &'static str,
        step: F,
    ) -> impl Future<Output = Result<T, StepError>> + Send
    where
        T: Serialize + DeserializeOwned + Send + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, StepError>> + Send + 'static,
    {
        // Restate polls the closure outside this call, so the parent is noted
        // now. The span itself starts in the closure: a replayed step does no
        // work and should not show up as if it had.
        let parent = Span::current();
        let run = self
            .run(move || async move {
                match traced(&parent, name, step()).await {
                    Ok(value) => Ok(Json(value)),
                    // A plain error makes Restate retry the step. No retry
                    // policy is set, so it uses the server's: backoff, then
                    // by default a pause after 70 attempts (ADR 0003).
                    Err(StepError::Transient(reason)) => Err(HandlerError::from(reason)),
                    Err(StepError::Terminal(reason)) => Err(TerminalError::new(reason).into()),
                }
            })
            .name(name);
        async move {
            run.await
                .map(Json::into_inner)
                .map_err(|error| StepError::Terminal(error.message().to_owned()))
        }
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = Result<(), StepError>> + Send {
        let timer = ContextTimers::sleep(self, duration);
        async move {
            timer
                .await
                .map_err(|error| StepError::Terminal(error.message().to_owned()))
        }
    }
}
