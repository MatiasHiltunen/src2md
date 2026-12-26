//! mdbook output format generation.
//!
//! This module generates mdbook-compatible output from collected files:
//! - SUMMARY.md with chapter structure
//! - One .md file per folder containing all files as sections
//! - Nested folders become nested chapters

use crate::utils::get_language_tag;
use crate::writer::{calculate_fence, read_text};
use anyhow::{Context, Result, ensure};
use ignore::DirEntry;
use log::{debug, info};
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};
use tokio::fs;

/// Represents a chapter in the mdbook structure.
/// Each chapter corresponds to a directory and contains files as sections.
#[derive(Debug, Default)]
struct Chapter {
    /// Files directly in this directory (relative paths within project)
    files: Vec<PathBuf>,
    /// Nested chapters (subdirectories)
    children: BTreeMap<String, Chapter>,
}

impl Chapter {
    fn new() -> Self {
        Self::default()
    }

    /// Inserts a file into the appropriate chapter based on its path.
    fn insert(&mut self, rel_path: &Path) {
        let components: Vec<_> = rel_path.components().collect();

        if components.len() == 1 {
            // File at this level
            self.files.push(rel_path.to_path_buf());
        } else {
            // File in a subdirectory
            let dir_name = components[0].as_os_str().to_string_lossy().to_string();
            let remaining: PathBuf = components[1..].iter().collect();

            self.children
                .entry(dir_name)
                .or_default()
                .insert(&remaining);
        }
    }

    /// Returns true if this chapter has any content (files or children with content).
    fn has_content(&self) -> bool {
        !self.files.is_empty() || self.children.values().any(|c| c.has_content())
    }
}

/// Generates mdbook output from collected files.
pub struct MdbookWriter {
    /// Root chapter containing the file structure
    root: Chapter,
    /// Project root for reading files
    project_root: PathBuf,
    /// Output directory for mdbook src/
    output_dir: PathBuf,
}

impl MdbookWriter {
    /// Creates a new MdbookWriter.
    pub fn new(project_root: PathBuf, output_dir: PathBuf) -> Self {
        Self {
            root: Chapter::new(),
            project_root,
            output_dir,
        }
    }

    /// Adds files to the chapter structure.
    pub fn add_files(&mut self, entries: &[DirEntry]) {
        // A second run may have collected the previous book. Resolve both paths
        // once, as the CLI accepts a relative output and an absolute project root.
        let output = self.output_dir.canonicalize().ok().and_then(|dir| {
            let root = self.project_root.canonicalize().ok()?;
            dir.strip_prefix(root).ok().map(Path::to_owned)
        });
        for entry in entries {
            let Ok(path) = entry.path().strip_prefix(&self.project_root) else {
                continue;
            };
            if path.as_os_str().is_empty()
                || !path.components().all(|c| matches!(c, Component::Normal(_)))
                || output.as_ref().is_some_and(|dir| path.starts_with(dir))
            {
                continue;
            }
            self.root.insert(path);
        }
    }

    /// Writes the complete mdbook structure to the output directory.
    pub async fn write(&self) -> Result<()> {
        // Create output directory
        fs::create_dir_all(&self.output_dir)
            .await
            .with_context(|| {
                format!("Failed to create output dir: {}", self.output_dir.display())
            })?;

        ensure!(
            fs::canonicalize(&self.output_dir).await?
                != fs::canonicalize(&self.project_root).await?,
            "mdBook output must be a separate directory from the project root"
        );

        let mut summary = String::from("# Summary\n\n");
        self.write_chapters(&self.root, Path::new(""), Path::new(""), &mut summary, 0)
            .await?;

        let summary_path = self.output_dir.join("SUMMARY.md");
        fs::write(&summary_path, summary)
            .await
            .with_context(|| "Failed to write SUMMARY.md")?;
        info!("Wrote: {}", summary_path.display());
        Ok(())
    }

    /// Write chapters and their summary entries together so the links always
    /// use the filenames chosen for the book, even for reserved chapter names.
    async fn write_chapters(
        &self,
        chapter: &Chapter,
        rel_path: &Path,
        src_path: &Path,
        summary: &mut String,
        depth: usize,
    ) -> Result<()> {
        // Chapter files and subdirectories share the same namespace. Reserve
        // both names, case-insensitively, so the book is portable to Windows.
        let mut used = HashSet::new();
        if depth == 0 {
            used.insert(String::from("summary.md"));
        }
        if depth == 0 && !chapter.files.is_empty() {
            used.insert(String::from("introduction.md"));
            let intro_path = self.output_dir.join("introduction.md");
            let content = self
                .generate_chapter_content(&chapter.files, src_path, "Introduction")
                .await?;
            fs::write(&intro_path, content)
                .await
                .with_context(|| "Failed to write introduction.md")?;
            info!("Wrote: {}", intro_path.display());
            summary.push_str("- [Introduction](./introduction.md)\n");
        }

        for (name, child) in &chapter.children {
            if !child.has_content() {
                continue;
            }

            // A backslash can be a literal filename character on Unix.
            let mut stem = name.replace(['\\', '<', '>', '#', '?', '\r', '\n', '\t'], "_");
            while used.contains(&stem.to_ascii_lowercase())
                || used.contains(&format!("{}.md", stem.to_ascii_lowercase()))
            {
                stem.insert(0, '_');
            }
            used.insert(stem.to_ascii_lowercase());
            used.insert(format!("{}.md", stem.to_ascii_lowercase()));

            let child_src_path = src_path.join(name);
            let md_file = rel_path.join(format!("{stem}.md"));
            let md_path = self.output_dir.join(&md_file);
            if let Some(parent) = md_path.parent() {
                fs::create_dir_all(parent)
                    .await
                    .with_context(|| format!("Failed to create dir: {}", parent.display()))?;
            }

            let content = self
                .generate_chapter_content(&child.files, &child_src_path, name)
                .await?;
            fs::write(&md_path, content)
                .await
                .with_context(|| format!("Failed to write {}", md_path.display()))?;
            info!("Wrote: {}", md_path.display());

            let indent = "  ".repeat(depth);
            let label = name
                .replace(['\n', '\r'], " ")
                .replace('\\', "\\\\")
                .replace('[', "\\[")
                .replace(']', "\\]");
            let link = format!("./{}", md_file.display());
            #[cfg(windows)]
            let link = link.replace('\\', "/");
            if link.contains([' ', '(', ')']) {
                summary.push_str(&format!("{indent}- [{label}](<{link}>)\n"));
            } else {
                summary.push_str(&format!("{indent}- [{label}]({link})\n"));
            }

            Box::pin(self.write_chapters(
                child,
                &rel_path.join(stem),
                &child_src_path,
                summary,
                depth + 1,
            ))
            .await?;
        }
        Ok(())
    }

    /// Generates the content for a chapter file.
    ///
    /// # Arguments
    /// * `files` - Filenames in this chapter (just the filename, not full path)
    /// * `src_path` - The source directory path prefix to find files
    /// * `title` - The chapter title
    async fn generate_chapter_content(
        &self,
        files: &[PathBuf],
        src_path: &Path,
        title: &str,
    ) -> Result<String> {
        let mut content = format!("# {}\n\n", title);

        for filename in files {
            // Construct full relative path: src_path + filename
            let rel_path = src_path.join(filename);
            let full_path = self.project_root.join(&rel_path);
            let file_content = self.read_file_content(&full_path, filename).await?;
            content.push_str(&file_content);
        }

        Ok(content)
    }

    /// Reads and formats a single file's content as a section.
    async fn read_file_content(&self, full_path: &Path, rel_path: &Path) -> Result<String> {
        let filename = rel_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");

        debug!("Processing: {}", rel_path.display());

        let Some(text) = read_text(full_path).await? else {
            return Ok(format!("## {filename}\n\n(binary file omitted)\n\n"));
        };

        // Get language tag for syntax highlighting
        let lang = get_language_tag(full_path);

        // Calculate fence length
        let fence = calculate_fence(&text);

        Ok(format!(
            "## {}\n\n{}{}\n{}\n{}\n\n",
            filename, fence, lang, text, fence
        ))
    }
}

/// Generates mdbook output from collected files.
///
/// # Arguments
/// * `entries` - Collected file entries
/// * `project_root` - Root directory of the project being processed
/// * `output_dir` - Directory to write mdbook src/ contents
pub async fn generate_mdbook(
    entries: &[DirEntry],
    project_root: &Path,
    output_dir: &Path,
) -> Result<()> {
    let mut writer = MdbookWriter::new(project_root.to_path_buf(), output_dir.to_path_buf());
    writer.add_files(entries);
    writer.write().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chapter_insert_single_file() {
        let mut chapter = Chapter::new();
        chapter.insert(Path::new("file.rs"));
        assert_eq!(chapter.files.len(), 1);
        assert!(chapter.children.is_empty());
    }

    #[test]
    fn test_chapter_insert_nested_file() {
        let mut chapter = Chapter::new();
        chapter.insert(Path::new("src/main.rs"));
        assert!(chapter.files.is_empty());
        assert!(chapter.children.contains_key("src"));
        assert_eq!(chapter.children["src"].files.len(), 1);
    }

    #[test]
    fn test_chapter_insert_deeply_nested() {
        let mut chapter = Chapter::new();
        chapter.insert(Path::new("src/utils/helpers.rs"));
        assert!(chapter.children.contains_key("src"));
        assert!(chapter.children["src"].children.contains_key("utils"));
        assert_eq!(chapter.children["src"].children["utils"].files.len(), 1);
    }

    #[test]
    fn test_chapter_has_content() {
        let mut chapter = Chapter::new();
        assert!(!chapter.has_content());

        chapter.insert(Path::new("file.rs"));
        assert!(chapter.has_content());
    }

    #[test]
    fn test_chapter_has_content_nested() {
        let mut chapter = Chapter::new();
        chapter.insert(Path::new("src/main.rs"));
        assert!(chapter.has_content());
        assert!(chapter.children["src"].has_content());
    }

    #[tokio::test]
    async fn repeated_generation_excludes_the_previous_book() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let book = root.join("book/src");
        fs::write(root.join("file.rs"), "fn main() {}").await?;

        for _ in 0..2 {
            let entries = crate::collect_files(root, None, &HashSet::new(), None, &HashSet::new())?;
            generate_mdbook(&entries, root, &book).await?;
            let summary = fs::read_to_string(book.join("SUMMARY.md")).await?;
            assert!(summary.contains("[Introduction]"));
            assert!(!summary.contains("[book]"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn nested_links_preserve_spaces_and_dots() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let book = root.join("book");
        fs::create_dir_all(root.join("my lib/v1.2")).await?;
        fs::write(root.join("my lib/v1.2/main.rs"), "fn main() {}").await?;
        let entries = crate::collect_files(root, None, &HashSet::new(), None, &HashSet::new())?;
        generate_mdbook(&entries, root, &book).await?;
        let summary = fs::read_to_string(book.join("SUMMARY.md")).await?;
        assert!(summary.contains("[v1.2](<./my lib/v1.2.md>)"));
        assert!(book.join("my lib/v1.2.md").is_file());
        Ok(())
    }

    #[tokio::test]
    async fn reserved_names_do_not_overwrite_the_book() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let book = root.join("book");
        fs::write(root.join("README.md"), "root content").await?;
        for dir in ["SUMMARY", "introduction", "_introduction"] {
            fs::create_dir(root.join(dir)).await?;
            fs::write(root.join(dir).join("file.txt"), dir).await?;
        }

        let entries = crate::collect_files(root, None, &HashSet::new(), None, &HashSet::new())?;
        generate_mdbook(&entries, root, &book).await?;
        let summary = fs::read_to_string(book.join("SUMMARY.md")).await?;
        assert!(summary.contains("[SUMMARY](./_SUMMARY.md)"));
        assert!(summary.contains("[introduction](./__introduction.md)"));
        assert!(
            fs::read_to_string(book.join("introduction.md"))
                .await?
                .contains("root content")
        );
        assert!(
            fs::read_to_string(book.join("__introduction.md"))
                .await?
                .contains("## file.txt")
        );
        Ok(())
    }

    #[tokio::test]
    async fn refuses_to_overwrite_project_root() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path();
        let path = root.join("SUMMARY.md");
        fs::write(&path, "original").await?;
        assert!(generate_mdbook(&[], root, root).await.is_err());
        assert_eq!(fs::read_to_string(path).await?, "original");
        Ok(())
    }

    #[test]
    fn test_calculate_fence_basic() {
        assert_eq!(calculate_fence("no backticks"), "```");
        assert_eq!(calculate_fence("```rust\ncode\n```"), "````");
        assert_eq!(calculate_fence("````\ncode\n````"), "`````");
    }

    #[test]
    fn test_calculate_fence_single_backticks() {
        // Single backticks (inline code) should still result in minimum 3-backtick fence
        assert_eq!(calculate_fence("`inline code`"), "```");
    }

    #[test]
    fn test_calculate_fence_double_backticks() {
        // Double backticks should still result in minimum 3-backtick fence
        assert_eq!(calculate_fence("``double``"), "```");
    }
}
