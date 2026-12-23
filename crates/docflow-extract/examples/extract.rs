//! Extracts one page image and prints the result as JSON.
//!
//! ```sh
//! export VLM_BASE_URL=http://localhost:8000/v1 VLM_MODEL=Qwen/Qwen2.5-VL-7B-Instruct
//! cargo run -p docflow-extract --example extract -- fixtures/receipts/specimen-receipt-001.png
//! cargo run -p docflow-extract --example extract -- page.png --kind receipt
//! ```

use std::process::ExitCode;

use docflow_core::DocumentKind;
use docflow_extract::{Extractor, PageImage, VlmConfig, VlmExtractor};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: extract <page.png|page.jpg> [--kind receipt|form]";
    let path = args.next().ok_or(usage)?;
    let hint = match (args.next().as_deref(), args.next()) {
        (None, _) => None,
        (Some("--kind"), Some(kind)) => Some(serde_json::from_value::<DocumentKind>(kind.into())?),
        _ => return Err(usage.into()),
    };

    let page = PageImage::new(std::fs::read(&path)?)?;
    let extractor = VlmExtractor::new(VlmConfig::from_env()?)?;
    match extractor.extract(&page, hint).await {
        Ok(extraction) => {
            println!("{}", serde_json::to_string_pretty(&extraction)?);
            Ok(())
        }
        Err(error) => {
            // Show what would be recorded, including whether a retry could help.
            eprintln!("{}", serde_json::to_string_pretty(&error.to_event())?);
            Err(error.into())
        }
    }
}
