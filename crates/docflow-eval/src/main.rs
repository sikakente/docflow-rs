//! The `docflow-eval` command. See `docs/evals.md`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use docflow_eval::baseline::Baseline;
use docflow_eval::{Case, cord, corrections, evaluate, label, replay};
use docflow_extract::{Extractor, VlmConfig, VlmExtractor};
use docflow_store::{PgEventStore, S3BlobStore};
use tracing_subscriber::EnvFilter;

/// Scores extractors against labelled documents.
#[derive(Debug, Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run an extractor over labelled pages and write a report.
    Run(RunArgs),
    /// Turn reviewer corrections in the event store into labelled pages.
    ExportCorrections(ExportArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// Our own label files next to their images.
    Labels,
    /// One split of the CORD dataset (`image/` and `json/`).
    Cord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Source {
    /// Recorded answers: deterministic, says nothing about a real model.
    Replay,
    /// The model server in `VLM_BASE_URL` and `VLM_MODEL`.
    Vlm,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[arg(long, value_enum, default_value = "replay")]
    extractor: Source,
    #[arg(long, value_enum, default_value = "labels")]
    format: Format,
    /// Directory of labelled pages.
    #[arg(long, default_value = "fixtures/receipts")]
    data: PathBuf,
    /// Recorded answers for `--extractor replay`.
    #[arg(long, default_value = "fixtures/model-outputs")]
    replay_dir: PathBuf,
    /// Evaluate only the first N pages.
    #[arg(long)]
    limit: Option<usize>,
    /// Accuracy that auto-approved fields must reach.
    #[arg(long, default_value_t = 0.95)]
    target_accuracy: f64,
    /// Where to write `report.md` and `report.json`.
    #[arg(long, default_value = "target/eval")]
    out: PathBuf,
    /// Fail if exact match is below this baseline.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Save this run as the new baseline.
    #[arg(long, conflicts_with = "baseline")]
    write_baseline: Option<PathBuf>,
    /// Put the results in the marked section of this README.
    #[arg(long)]
    update_readme: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct ExportArgs {
    /// Holds real document content: keep it out of the repository.
    #[arg(long, default_value = "data/corrections")]
    out: PathBuf,
    #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
    database_url: String,
    #[arg(long, env = "S3_ENDPOINT")]
    s3_endpoint: Option<String>,
    #[arg(long, env = "S3_BUCKET")]
    s3_bucket: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let result = match Cli::parse().command {
        Command::Run(args) => run(&args).await,
        Command::ExportCorrections(args) => export(&args).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: &RunArgs) -> anyhow::Result<()> {
    ensure!(
        args.update_readme.is_none() || args.extractor == Source::Vlm,
        "--update-readme needs --extractor vlm: replayed answers are not model results"
    );
    let cases = load(args)?;
    let extractor: Box<dyn Extractor> = match args.extractor {
        Source::Replay => Box::new(replay::extractor(&args.replay_dir, &cases)?),
        Source::Vlm => Box::new(VlmExtractor::new(VlmConfig::from_env()?)?),
    };
    let dataset = args.data.to_string_lossy();
    let report = evaluate(extractor.as_ref(), &cases, &dataset, args.target_accuracy).await;

    fs::create_dir_all(&args.out)?;
    let markdown = report.to_markdown();
    fs::write(args.out.join("report.md"), &markdown)?;
    write_json(&args.out.join("report.json"), &report)?;
    println!("{markdown}");

    // Written before this check, so the errors can be read in the report.
    if let Some(first) = report.failed.first() {
        ensure!(
            report.failed.len() < cases.len(),
            "every page failed, so there is nothing to score; the first error was: {}",
            first.error
        );
    }
    if let Some(path) = &args.update_readme {
        let readme = fs::read_to_string(path)?;
        fs::write(path, report.update_readme(&readme)?)?;
    }
    if let Some(path) = &args.write_baseline {
        write_json(path, &Baseline::from_report(&report))?;
    }
    if let Some(path) = &args.baseline {
        let text = fs::read_to_string(path)
            .with_context(|| format!("can't read the baseline {}", path.display()))?;
        serde_json::from_str::<Baseline>(&text)?.check(&report)?;
    }
    Ok(())
}

fn load(args: &RunArgs) -> anyhow::Result<Vec<Case>> {
    match args.format {
        Format::Cord => cord::load(&args.data, args.limit),
        Format::Labels => {
            let mut cases = label::load_dir(&args.data)?;
            cases.truncate(args.limit.unwrap_or(usize::MAX));
            Ok(cases)
        }
    }
}

async fn export(args: &ExportArgs) -> anyhow::Result<()> {
    let events = PgEventStore::connect(&args.database_url)
        .await
        .context("failed to connect to Postgres (DATABASE_URL)")?;
    let blobs = S3BlobStore::from_env(args.s3_endpoint.as_deref(), &args.s3_bucket).await;
    let ids = events.reviewed_documents().await?;
    let exported = corrections::export(&events, &blobs, &ids, &args.out).await?;
    println!(
        "{} of {} reviewed documents had corrections; written to {}",
        exported.written,
        ids.len(),
        args.out.display()
    );
    for (id, error) in &exported.failed {
        eprintln!("document {id}: {error:#}");
    }
    ensure!(
        exported.failed.is_empty(),
        "{} documents could not be exported",
        exported.failed.len()
    );
    Ok(())
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(value)?;
    fs::write(path, json + "\n").with_context(|| format!("can't write {}", path.display()))
}
