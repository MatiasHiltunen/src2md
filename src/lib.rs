//! # src2md Library
//!
//! This crate can be used to:
//!
//! - Collect all source/text files under given path and compile them into a Markdown file
//! - Restore original source files back from a generated Markdown file (requires `restore` feature)
//! - Clone and process git repositories (requires `git` feature)
//! - Generate mdbook-compatible output (requires `mdbook` feature)
//!
//! ## Features
//!
//! - `restore` (default) - Enables restoring files from Markdown via `--restore`
//! - `git` (default) - Enables git repository cloning support via `--git <url>`
//! - `mdbook` (default) - Enables mdbook format output via `--mdbook <dir>`
//!
//! To use only the core bundling functionality without optional features:
//! ```toml
//! src2md = { version = "0.1", default-features = false }
//! ```
//!
//! ## Default Exclusions
//!
//! The following are always excluded by default:
//! - Hidden files and directories (starting with `.`)
//! - Lock files (package-lock.json, yarn.lock, Cargo.lock, etc.)
//! - Symbolic links and previous src2md output files
//!
//! ## Usage
//!
//! ### To generate a Markdown file:
//!
//! ```rust,no_run
//! use src2md::{Config, run_src2md};
//! use std::collections::HashSet;
//! use std::path::PathBuf;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     let config = Config {
//!         output_path: PathBuf::from("output.md"),
//!         ignore_file: None,
//!         specific_paths: HashSet::new(),
//!         project_root: std::env::current_dir()?,
//!         #[cfg(feature = "restore")]
//!         restore_input: None,
//!         #[cfg(feature = "restore")]
//!         restore_path: None,
//!         verbosity: 0,
//!         fail_fast: true,
//!         extensions: HashSet::new(),
//!         #[cfg(feature = "git")]
//!         git_url: None,
//!         #[cfg(feature = "git")]
//!         git_branch: None,
//!         #[cfg(feature = "mdbook")]
//!         mdbook_output: None,
//!     };
//!
//!     run_src2md(config).await
//! }
//! ```

pub mod cli;
#[cfg(feature = "restore")]
pub mod extractor;
pub mod filewalker;
pub mod utils;
pub mod writer;

#[cfg(feature = "git")]
pub mod git;

#[cfg(feature = "mdbook")]
pub mod mdbook;

pub use cli::Config;
#[cfg(feature = "restore")]
pub use extractor::extract_from_markdown;
pub use filewalker::collect_files;
pub use writer::{MarkdownWriter, OUTPUT_MAGIC_BYTES, OUTPUT_MAGIC_HEADER};

#[cfg(feature = "git")]
pub use git::{ClonedRepo, clone_repository, repo_name_from_url};

#[cfg(feature = "mdbook")]
pub use mdbook::generate_mdbook;

use anyhow::{Context, Result, ensure};
use log::info;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tokio::fs::File;
use tokio::io::BufWriter;

/// Generate a Markdown file from source/text files
///
/// If `fail_fast` is true in the config, stops on first error.
/// Otherwise, logs input errors and continues processing remaining files.
/// Errors writing the output always stop the operation.
///
/// # Output File Handling
///
/// The output file and any previous src2md outputs are automatically excluded
/// from collection to prevent:
/// - Race conditions (writing while reading the same file)
/// - Self-inclusion (including previous outputs in new outputs)
///
/// # Default Exclusions
///
/// Hidden files, lock files, and previous src2md outputs are always excluded.
/// Use the `extensions` field to filter by file type.
pub async fn run_src2md(config: Config) -> Result<()> {
    write_bundle(
        &config.project_root,
        &config.output_path,
        config.ignore_file.as_ref(),
        &config.specific_paths,
        &config.extensions,
        config.fail_fast,
    )
    .await
}

/// Generate a Markdown file from a specific directory path.
///
/// Useful when you have a path (e.g., from a cloned git repo) and want to
/// process it without constructing a full Config.
pub async fn run_src2md_on_path(
    project_root: PathBuf,
    output_path: PathBuf,
    ignore_file: Option<PathBuf>,
    extensions: &HashSet<String>,
    fail_fast: bool,
) -> Result<()> {
    write_bundle(
        &project_root,
        &output_path,
        ignore_file.as_ref(),
        &HashSet::new(),
        extensions,
        fail_fast,
    )
    .await
}

async fn write_bundle(
    project_root: &Path,
    output_path: &PathBuf,
    ignore_file: Option<&PathBuf>,
    specific_paths: &HashSet<PathBuf>,
    extensions: &HashSet<String>,
    fail_fast: bool,
) -> Result<()> {
    info!("Output file: {}", output_path.display());
    // Resolve the selection before opening the destination for writing.
    let canonical_output = output_path.canonicalize().ok();
    for path in specific_paths {
        let input = path
            .canonicalize()
            .with_context(|| format!("Cannot access input {}", path.display()))?;
        ensure!(
            canonical_output.as_ref() != Some(&input),
            "Input and output are the same file: {}",
            path.display()
        );
    }
    let entries = collect_files(
        project_root,
        ignore_file,
        specific_paths,
        Some(output_path),
        extensions,
    )?;

    info!("Processing {} files", entries.len());
    let file = File::create(output_path)
        .await
        .with_context(|| format!("Failed to create {}", output_path.display()))?;
    let mut writer = MarkdownWriter::new(BufWriter::new(file));
    for entry in entries {
        writer
            .write_entry_with_policy(&entry, project_root, fail_fast)
            .await?;
    }
    writer.flush().await?;
    info!("Done: {}", output_path.display());
    Ok(())
}
