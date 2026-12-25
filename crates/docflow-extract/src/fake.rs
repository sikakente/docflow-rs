//! A deterministic extractor for tests.
//!
//! The workflow and API tests need extraction results without a GPU, and
//! they need failures on demand to exercise retries. The same page always
//! gets the same answer.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use docflow_core::DocumentKind;

use crate::error::ExtractError;
use crate::extractor::{Extraction, Extractor, PageImage};
use crate::schema;

/// Returns scripted extractions keyed by page bytes, and a fallback for any
/// other page.
#[derive(Debug)]
pub struct FakeExtractor {
    pages: HashMap<Bytes, Extraction>,
    fallback: Extraction,
    /// Calls left that fail before the fake starts answering.
    failures_left: AtomicU32,
    calls: AtomicU32,
}

impl FakeExtractor {
    #[must_use]
    pub fn new(fallback: Extraction) -> Self {
        Self {
            pages: HashMap::new(),
            fallback,
            failures_left: AtomicU32::new(0),
            calls: AtomicU32::new(0),
        }
    }

    /// Answers `extraction` for a page with exactly these bytes.
    #[must_use]
    pub fn with_page(mut self, page: &PageImage, extraction: Extraction) -> Self {
        self.pages.insert(page.bytes().clone(), extraction);
        self
    }

    /// Fails the next `times` calls with a retryable malformed-output error,
    /// as a model having a bad moment would.
    #[must_use]
    pub fn failing(self, times: u32) -> Self {
        self.failures_left.store(times, Ordering::SeqCst);
        self
    }

    /// How many times `extract` has been called.
    #[must_use]
    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Extractor for FakeExtractor {
    async fn extract(
        &self,
        page: &PageImage,
        hint: Option<DocumentKind>,
    ) -> Result<Extraction, ExtractError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // Same rule as the real client: a hint without a schema is refused.
        schema::for_hint(hint)?;
        // A compare-and-swap loop rather than `fetch_update`, which newer
        // toolchains deprecate in favour of a method our MSRV lacks.
        let mut left = self.failures_left.load(Ordering::SeqCst);
        let failed = loop {
            if left == 0 {
                break false;
            }
            match self.failures_left.compare_exchange(
                left,
                left - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break true,
                Err(current) => left = current,
            }
        };
        if failed {
            return Err(ExtractError::MalformedOutput {
                reason: "scripted failure".into(),
                raw: String::new(),
            });
        }
        Ok(self
            .pages
            .get(page.bytes())
            .unwrap_or(&self.fallback)
            .clone())
    }
}

#[cfg(test)]
mod tests {
    use docflow_core::Confidence;

    use super::*;

    fn extraction(kind: DocumentKind) -> Extraction {
        Extraction {
            kind,
            confidence: Confidence::new(0.9).unwrap(),
            fields: vec![],
            model: "fake".into(),
        }
    }

    fn png(tail: &[u8]) -> PageImage {
        // The start of a 16 x 16 PNG. Nothing here decodes it.
        let start =
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x10\0\0\0\x10\x08\x02\0\0\0crc.\0\0\0\0IDAT";
        PageImage::new([&start[..], tail].concat()).unwrap()
    }

    #[tokio::test]
    async fn answers_by_page_and_falls_back_for_others() {
        let receipt = png(b"receipt");
        let fake = FakeExtractor::new(extraction(DocumentKind::Unknown))
            .with_page(&receipt, extraction(DocumentKind::Receipt));

        let found = fake.extract(&receipt, None).await.unwrap();
        assert_eq!(found.kind, DocumentKind::Receipt);
        let other = fake.extract(&png(b"other"), None).await.unwrap();
        assert_eq!(other.kind, DocumentKind::Unknown);
        assert_eq!(fake.calls(), 2);
    }

    #[tokio::test]
    async fn fails_the_scripted_number_of_times_then_succeeds() {
        let fake = FakeExtractor::new(extraction(DocumentKind::Form)).failing(2);
        let page = png(b"form");

        for _ in 0..2 {
            let error = fake.extract(&page, None).await.unwrap_err();
            assert!(error.is_retryable());
        }
        assert!(fake.extract(&page, None).await.is_ok());
    }

    #[tokio::test]
    async fn refuses_hints_without_a_schema() {
        let fake = FakeExtractor::new(extraction(DocumentKind::Unknown));
        let error = fake
            .extract(&png(b"x"), Some(DocumentKind::Invoice))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            ExtractError::UnsupportedKind(DocumentKind::Invoice)
        ));
    }
}
