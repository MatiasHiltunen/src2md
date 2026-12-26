//! Git repository cloning support.
//!
//! This module provides functionality to clone git repositories into temporary
//! directories for processing by src2md. It is only available when the `git`
//! feature is enabled.
//!
//! # Example
//!
//! ```rust,no_run
//! use src2md::git::clone_repository;
//!
//! let cloned = clone_repository("https://github.com/user/repo", None)?;
//! println!("{}", cloned.path().display());
//! // Dropping cloned removes the temporary checkout.
//! # Ok::<(), anyhow::Error>(())
//! ```

use anyhow::{Context, Result};
use git2::{FetchOptions, ProxyOptions, RemoteCallbacks, build::RepoBuilder};
use log::{debug, info};
use std::path::PathBuf;
use tempfile::TempDir;

/// Result of cloning a repository.
///
/// Contains the temporary directory handle (which cleans up on drop) and
/// the path to the cloned repository root.
pub struct ClonedRepo {
    /// The temporary directory containing the clone.
    /// Dropping this will delete the cloned repository.
    pub temp_dir: TempDir,
    /// Path to the repository root within the temp directory.
    pub path: PathBuf,
}

impl ClonedRepo {
    /// Returns the path to the cloned repository.
    pub fn path(&self) -> &PathBuf {
        &self.path
    }
}

/// Clones a git repository from the given URL into a temporary directory.
///
/// # Arguments
///
/// * `url` - The git URL to clone (HTTPS or SSH)
/// * `branch` - Optional branch name to checkout (defaults to the default branch)
///
/// # Returns
///
/// A `ClonedRepo` containing the temporary directory and path to the clone.
/// The temporary directory is automatically cleaned up when `ClonedRepo` is dropped.
///
/// # Errors
///
/// Returns an error if:
/// - The URL is invalid
/// - The repository cannot be cloned (network error, auth failure, etc.)
/// - The temporary directory cannot be created
pub fn clone_repository(url: &str, branch: Option<&str>) -> Result<ClonedRepo> {
    info!("Cloning repository");

    // Create a temporary directory for the clone
    let temp_dir = TempDir::new().context("Failed to create temporary directory for git clone")?;

    let clone_path = temp_dir.path().to_path_buf();
    debug!("Clone target: {}", clone_path.display());

    // Set up progress callbacks for verbose output
    let mut callbacks = RemoteCallbacks::new();
    callbacks.transfer_progress(|progress| {
        if progress.received_objects() == progress.total_objects() {
            debug!(
                "Resolving deltas: {}/{}",
                progress.indexed_deltas(),
                progress.total_deltas()
            );
        } else {
            debug!(
                "Receiving objects: {}/{} ({} bytes)",
                progress.received_objects(),
                progress.total_objects(),
                progress.received_bytes()
            );
        }
        true
    });

    // Configure fetch options
    let mut fetch_opts = FetchOptions::new();
    let mut proxy = ProxyOptions::new();
    proxy.auto();
    fetch_opts.proxy_options(proxy).remote_callbacks(callbacks);
    // Note: We do NOT use shallow clone (depth(1)) as it can miss files in some edge cases

    // Build and execute the clone
    let mut builder = RepoBuilder::new();
    builder.fetch_options(fetch_opts);

    if let Some(branch_name) = branch {
        debug!("Checking out branch: {}", branch_name);
        builder.branch(branch_name)?;
    }

    builder
        .clone(url, &clone_path)
        .context("Failed to clone repository")?;

    info!("Clone complete: {}", clone_path.display());

    Ok(ClonedRepo {
        temp_dir,
        path: clone_path,
    })
}

/// Extracts the repository name from a git URL.
///
/// # Examples
///
/// ```rust
/// use src2md::repo_name_from_url;
/// assert_eq!(repo_name_from_url("https://github.com/user/repo.git").as_deref(), Some("repo"));
/// assert_eq!(repo_name_from_url("git@github.com:user/repo.git").as_deref(), Some("repo"));
/// ```
pub fn repo_name_from_url(url: &str) -> Option<String> {
    let url = url.split(['?', '#']).next()?.trim_end_matches('/');
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?.1
    } else {
        url.split_once(':')?.1
    };
    let last = path.rsplit('/').next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    if matches!(name, "" | "." | "..") || name.contains(['\\', ':']) {
        return None;
    }
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_repo_name_from_https_url() {
        assert_eq!(
            repo_name_from_url("https://github.com/user/myrepo.git"),
            Some("myrepo".to_string())
        );
        assert_eq!(
            repo_name_from_url("https://github.com/user/myrepo"),
            Some("myrepo".to_string())
        );
        assert_eq!(
            repo_name_from_url("https://gitlab.com/group/subgroup/project.git"),
            Some("project".to_string())
        );
    }

    #[test]
    fn test_repo_name_from_ssh_url() {
        assert_eq!(
            repo_name_from_url("git@github.com:user/myrepo.git"),
            Some("myrepo".to_string())
        );
        assert_eq!(
            repo_name_from_url("git@github.com:user/myrepo"),
            Some("myrepo".to_string())
        );
    }

    #[test]
    fn test_repo_name_strips_url_extras() {
        assert_eq!(
            repo_name_from_url("https://example.com/team/demo.git/?ref=main#readme").as_deref(),
            Some("demo")
        );
        assert_eq!(repo_name_from_url("https://example.com/"), None);
    }

    #[test]
    fn test_repo_name_invalid_url() {
        assert_eq!(repo_name_from_url("not-a-url"), None);
        assert_eq!(repo_name_from_url(""), None);
    }
}
