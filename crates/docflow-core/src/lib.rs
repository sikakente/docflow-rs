//! Domain model for docflow.
//!
//! The core idea: a document's state is never written directly. Every change is
//! an [`events::DocumentEvent`] appended to a log, and [`state::DocumentState`]
//! is a pure fold over that log. That gives us replay, an audit trail for every
//! extracted value, and one place where status rules live.

pub mod currency;
pub mod document;
pub mod events;
pub mod extraction;
pub mod ids;
pub mod image_size;
pub mod media;
pub mod reconcile;
pub mod state;

pub use document::{Document, DocumentKind};
pub use events::DocumentEvent;
pub use extraction::{BoundingBox, Confidence, ExtractedField, FieldValue};
pub use ids::{DocumentId, JobId};
pub use image_size::check_image_size;
pub use media::MediaType;
pub use reconcile::{ReconcileConfig, Reconciliation};
pub use state::{DocumentState, DocumentStatus};
