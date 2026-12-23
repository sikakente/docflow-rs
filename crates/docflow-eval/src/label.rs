//! Labelled pages: an image and what an extractor should find on it.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use docflow_core::{BoundingBox, DocumentKind, FieldValue};
use docflow_extract::PageImage;
use serde::{Deserialize, Serialize};

/// In [`Label::unlabelled`], stands for every field.
pub const EVERYTHING: &str = "*";

/// The JSON file next to each page image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    /// True for synthetic pages. Labels exported from real documents are not
    /// specimens and must not be committed.
    pub specimen: bool,
    /// File name of the page, in the same directory.
    pub image: String,
    pub kind: DocumentKind,
    pub fields: Vec<LabelField>,
    /// Field groups (`merchant`, `line_items[].amount`) this label knows
    /// nothing about, or [`EVERYTHING`]. A prediction for one is ignored
    /// rather than counted as invented, because the page may well show it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlabelled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelField {
    pub name: String,
    /// `null` means there is no right value here (a reviewer rejected it), so
    /// any prediction is wrong.
    pub value: Option<FieldValue>,
    #[serde(default)]
    pub raw_text: String,
    #[serde(default)]
    pub evidence: Vec<BoundingBox>,
    /// False when no person has checked the value. Such a field helps line up
    /// table rows but is never scored: it is only what an earlier model said.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub verified: bool,
}

const fn yes() -> bool {
    true
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
const fn is_true(value: &bool) -> bool {
    *value
}

/// One page to evaluate.
#[derive(Debug, Clone)]
pub struct Case {
    /// The label's file stem, such as `specimen-receipt-001`.
    pub id: String,
    pub page: PageImage,
    pub label: Label,
}

/// Loads every `*.json` label in `dir` with its image, in name order. One
/// unreadable label fails the load: skipping it would quietly change what the
/// score means.
pub fn load_dir(dir: &Path) -> anyhow::Result<Vec<Case>> {
    let mut cases = Vec::new();
    for path in json_files(dir)? {
        let label: Label = read_json(&path)?;
        cases.push(Case {
            id: stem(&path),
            page: read_page(&dir.join(&label.image))?,
            label,
        });
    }
    if cases.is_empty() {
        bail!("no labels (*.json) in {}", dir.display());
    }
    Ok(cases)
}

pub(crate) fn json_files(dir: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let entries = fs::read_dir(dir).with_context(|| format!("can't read {}", dir.display()))?;
    let mut paths = entries
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "json"));
    paths.sort();
    Ok(paths)
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text =
        fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

pub(crate) fn read_page(path: &Path) -> anyhow::Result<PageImage> {
    let bytes = fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    PageImage::new(bytes).with_context(|| path.display().to_string())
}

pub(crate) fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
