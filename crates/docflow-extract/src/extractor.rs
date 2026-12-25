//! The extractor contract the workflow depends on.

use async_trait::async_trait;
use bytes::Bytes;
use docflow_core::{
    Confidence, DocumentEvent, DocumentKind, ExtractedField, MediaType, check_image_size,
};
use serde::{Deserialize, Serialize};

use crate::error::ExtractError;

/// One page, as image bytes the model can read.
///
/// Built only through [`PageImage::new`], so a PDF or an arbitrary blob never
/// reaches the model: the type and the size in pixels are checked from the
/// bytes, as on upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageImage {
    bytes: Bytes,
    media_type: MediaType,
}

impl PageImage {
    pub fn new(bytes: impl Into<Bytes>) -> Result<Self, ExtractError> {
        let bytes = bytes.into();
        match MediaType::sniff(&bytes) {
            Some(media_type @ (MediaType::Png | MediaType::Jpeg)) => {
                check_image_size(media_type, &bytes)
                    .map_err(|error| ExtractError::UnsupportedImage(error.to_string()))?;
                Ok(Self { bytes, media_type })
            }
            Some(MediaType::Pdf) => Err(ExtractError::UnsupportedImage(
                "PDFs must be rendered to page images first".into(),
            )),
            None => Err(ExtractError::UnsupportedImage(
                "not a PNG or JPEG image".into(),
            )),
        }
    }

    #[must_use]
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    #[must_use]
    pub fn media_type(&self) -> MediaType {
        self.media_type
    }
}

/// What the model found on a page, validated and typed.
///
/// Deserialisable so the workflow can journal it: on a replay the recorded
/// extraction is reused instead of asking the model again, which could give a
/// different answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extraction {
    pub kind: DocumentKind,
    /// The model's confidence in `kind`.
    pub confidence: Confidence,
    pub fields: Vec<ExtractedField>,
    /// The model that produced this, as reported by the server. Recorded on
    /// every event so results can be compared across model versions.
    pub model: String,
}

impl Extraction {
    /// The events that record this extraction: `Classified`, then one
    /// `FieldExtracted` per field. `ExtractionCompleted` is not included: the
    /// workflow appends it after reconciliation has flagged any fields.
    #[must_use]
    pub fn into_events(self) -> Vec<DocumentEvent> {
        let mut events = Vec::with_capacity(self.fields.len() + 1);
        events.push(DocumentEvent::Classified {
            kind: self.kind,
            confidence: self.confidence,
            model: self.model.clone(),
        });
        events.extend(
            self.fields
                .into_iter()
                .map(|field| DocumentEvent::FieldExtracted {
                    field,
                    model: self.model.clone(),
                }),
        );
        events
    }
}

/// Classifies a page and extracts its fields.
///
/// `hint` is a kind the caller already believes the page to be (from an
/// earlier classification or a reviewer). With a hint, the model is held to
/// that kind's schema; without one, it chooses the kind as well.
#[async_trait]
pub trait Extractor: Send + Sync {
    async fn extract(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start of a 16 x 16 PNG: enough to check its size, not to decode.
    const PNG: &[u8] =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x10\x08\x02\0\0\0crc.\0\0\0\0IDAT";

    #[test]
    fn only_png_and_jpeg_pages_are_accepted() {
        assert!(PageImage::new(PNG).is_ok());
        assert!(matches!(
            PageImage::new(&b"%PDF-1.7"[..]),
            Err(ExtractError::UnsupportedImage(_))
        ));
        assert!(PageImage::new(&b"hello"[..]).is_err());
        // The right first bytes, but no size to check.
        assert!(PageImage::new(&[0xFF, 0xD8, 0xFF, 0xE0][..]).is_err());
    }

    #[test]
    fn an_extraction_is_recorded_as_classified_then_fields() {
        let extraction = Extraction {
            kind: DocumentKind::Unknown,
            confidence: Confidence::new(0.4).unwrap(),
            fields: vec![],
            model: "m".into(),
        };
        let events = extraction.into_events();
        assert!(matches!(events[..], [DocumentEvent::Classified { .. }]));
    }
}
