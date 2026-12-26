use anyhow::Result;
use log::LevelFilter;
#[cfg(any(feature = "mdbook", feature = "restore"))]
use log::info;
use src2md::cli::parse_args;
#[cfg(feature = "restore")]
use src2md::extractor::extract_from_markdown;
#[cfg(feature = "mdbook")]
use src2md::filewalker::collect_files;
#[cfg(feature = "mdbook")]
use src2md::mdbook::generate_mdbook;

fn init_logger(verbosity: u8) {
    let level = match verbosity {
        0 => LevelFilter::Warn,
        1 => LevelFilter::Info,
        2 => LevelFilter::Debug,
        _ => LevelFilter::Trace,
    };

    env_logger::Builder::new()
        .filter_level(level)
        .format_target(false)
        .format_timestamp_secs()
        .init();
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = parse_args()?;
    init_logger(config.verbosity);

    // Handle restore mode (requires feature)
    #[cfg(feature = "restore")]
    if let Some(input) = &config.restore_input {
        info!("Restoring files from: {}", input.display());
        extract_from_markdown(input, config.restore_path.as_ref()).await?;
        info!("Restore complete");
        return Ok(());
    }

    // Handle git mode (requires feature)
    #[cfg(feature = "git")]
    if let Some(ref git_url) = config.git_url {
        return run_git_mode(&config, git_url).await;
    }

    // Handle mdbook mode (requires feature)
    #[cfg(feature = "mdbook")]
    if let Some(ref output_dir) = config.mdbook_output {
        return run_mdbook_mode(&config, output_dir).await;
    }

    // Standard mode: process local directory
    src2md::run_src2md(config).await
}

/// Keep the temporary directory alive until all files have been read.
#[cfg(feature = "git")]
async fn run_git_mode(config: &src2md::Config, git_url: &str) -> Result<()> {
    let cloned = src2md::clone_repository(git_url, config.git_branch.as_deref())?;
    src2md::run_src2md_on_path(
        cloned.path().clone(),
        config.output_path.clone(),
        config.ignore_file.clone(),
        &config.extensions,
        config.fail_fast,
    )
    .await
}

/// Generate mdbook format output from a local directory.
#[cfg(feature = "mdbook")]
async fn run_mdbook_mode(config: &src2md::Config, output_dir: &std::path::Path) -> Result<()> {
    info!("Output directory: {}", output_dir.display());

    if !config.extensions.is_empty() {
        info!("Filtering by extensions: {:?}", config.extensions);
    }

    let entries = collect_files(
        &config.project_root,
        config.ignore_file.as_ref(),
        &config.specific_paths,
        None, // No single output file to exclude
        &config.extensions,
    )?;

    info!("Processing {} files into mdbook format", entries.len());

    generate_mdbook(&entries, &config.project_root, output_dir).await?;

    info!("Done: {}", output_dir.display());
    Ok(())
}
