use anyhow::{Context, Result, ensure};
use log::debug;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use tempfile::NamedTempFile;

/// Extract files from a src2md Markdown bundle into the given directory, or the
/// current directory. Paths must be relative and must not traverse symlinks.
pub async fn extract_from_markdown(md_path: &Path, extract_root: Option<&PathBuf>) -> Result<()> {
    let source = md_path.to_path_buf();
    let root = extract_root.cloned().unwrap_or_else(|| PathBuf::from("."));
    tokio::task::spawn_blocking(move || {
        let content = fs::read_to_string(&source)
            .with_context(|| format!("Failed to read markdown file: {}", source.display()))?;
        let source = source.canonicalize()?;
        let files = fenced_files(&content)?;
        for (path, code) in &files {
            restore_file(&source, &root, path, code)
                .with_context(|| format!("Failed to restore {}", path.display()))?;
        }
        debug!("Extracted {} files", files.len());
        Ok(())
    })
    .await?
}

fn restore_file(source: &Path, root: &Path, path: &Path, code: &str) -> Result<()> {
    let dest = root.join(path);
    for relative in path.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        let entry = root.join(relative);
        match entry.symlink_metadata() {
            Ok(meta) => ensure!(
                !meta.is_symlink(),
                "Refusing to follow symlink {}",
                entry.display()
            ),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    let parent = dest.parent().context("Missing restore directory")?;
    fs::create_dir_all(parent)?;
    // Replace the directory entry, so even an existing hard link cannot cause
    // writes to another file. Keep permissions when replacing a regular file.
    let mut temp = NamedTempFile::new_in(parent)?;
    if dest.try_exists()? {
        ensure!(
            dest.canonicalize()? != source,
            "Refusing to overwrite the input bundle"
        );
        let meta = dest.metadata()?;
        ensure!(
            meta.is_file() && !meta.permissions().readonly(),
            "Destination is not a writable file"
        );
        temp.as_file().set_permissions(meta.permissions())?;
    }
    temp.write_all(code.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&dest)?;
    Ok(())
}

/// Pair headings and fences in a single pass. Unfenced binary placeholders
/// have no payload. Everything inside a fence is literal source text.
fn fenced_files(content: &str) -> Result<Vec<(&Path, &str)>> {
    let mut files = Vec::new();
    let mut header = None;
    let mut fence = None;
    let mut offset = 0;

    for line in content.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);

        if let Some((ticks, code_start, newline)) = fence {
            if body == ticks {
                if let Some(path) = header.take() {
                    let code = &content[code_start..start];
                    // Remove only the separator added by the writer. In an LF
                    // bundle a source file can itself end with a lone CR.
                    files.push((path, code.strip_suffix(newline).unwrap_or(code)));
                }
                fence = None;
            }
        } else if let Some(name) = body.strip_prefix("## ") {
            let path = Path::new(name);
            ensure!(
                path.file_name().is_some()
                    && path
                        .components()
                        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
                "Invalid restore path in header: {name:?}"
            );
            header = Some(path);
        } else {
            let info = body.trim_start_matches('`');
            let len = body.len() - info.len();
            if len >= 3 && !info.contains('`') {
                let newline = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
                fence = Some((&body[..len], offset, newline));
            }
        }
    }
    ensure!(
        fence.is_none() || header.is_none(),
        "Unclosed code fence in bundle"
    );
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn parses_crlf_bundle_and_preserves_original_newline() {
        let bundle = "## demo.cpp\r\n\r\n```c++\r\nint main() {}\r\n\r\n```\r\n";
        assert_eq!(
            fenced_files(bundle).unwrap(),
            [(Path::new("demo.cpp"), "int main() {}\r\n")]
        );
    }

    #[test]
    fn rejects_invalid_paths_and_unterminated_fences() {
        for name in ["/absolute", "a/../b", ".", ""] {
            assert!(fenced_files(&format!("## {name}\n```\ntext\n```\n")).is_err());
        }
        assert!(fenced_files("## incomplete.txt\n```\nunfinished").is_err());
    }

    #[tokio::test]
    async fn restore_preserves_the_input_bundle() -> Result<()> {
        let temp = tempdir()?;
        let root = temp.path().to_owned();
        let bundle = root.join("bundle.md");
        let text = "## bundle.md\n\n```\nreplacement\n```\n";
        fs::write(&bundle, text)?;
        assert!(extract_from_markdown(&bundle, Some(&root)).await.is_err());
        assert_eq!(fs::read_to_string(bundle)?, text);
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restore_does_not_follow_links() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempdir()?;
        let root = temp.path().join("restore");
        fs::create_dir(&root)?;
        let bundle = temp.path().join("bundle.md");
        let other = temp.path().join("other");
        fs::write(&other, "unchanged")?;
        symlink(temp.path(), root.join("dir"))?;
        symlink(&other, root.join("link"))?;
        for name in ["dir/other", "link"] {
            fs::write(&bundle, format!("## {name}\n\n```\nreplacement\n```\n"))?;
            assert!(extract_from_markdown(&bundle, Some(&root)).await.is_err());
        }
        fs::hard_link(&other, root.join("hardlink"))?;
        fs::write(&bundle, "## hardlink\n\n```\nreplacement\n```\n")?;
        extract_from_markdown(&bundle, Some(&root)).await?;
        assert_eq!(fs::read_to_string(root.join("hardlink"))?, "replacement");
        assert_eq!(fs::read_to_string(other)?, "unchanged");
        Ok(())
    }

    #[test]
    fn test_extract_fenced_code_simple() {
        let block = r#"

```rust
fn main() {}
```
"#;
        let bundle = format!("## file.md\n{block}");
        let code = fenced_files(&bundle).unwrap()[0].1;
        assert_eq!(code, "fn main() {}");
    }

    #[test]
    fn test_extract_fenced_code_with_nested_fences() {
        let block = r#"

````markdown
# Example

```rust
fn main() {}
```
````
"#;
        let bundle = format!("## file.md\n{block}");
        let code = fenced_files(&bundle).unwrap()[0].1;
        assert!(code.contains("```rust"));
        assert!(code.contains("fn main() {}"));
    }

    #[test]
    fn test_extract_fenced_code_five_backticks() {
        let block = r#"

`````markdown
Here's a nested block:

````rust
fn nested() {}
````
`````
"#;
        let bundle = format!("## file.md\n{block}");
        let code = fenced_files(&bundle).unwrap()[0].1;
        assert!(code.contains("````rust"));
    }

    #[tokio::test]
    async fn test_extract_simple_file() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        fs::write(
            &md_path,
            r#"## src/main.rs

```rust
fn main() {
    println!("Hello, world!");
}
```

## src/lib.rs

```rust
pub fn add(a: i32, b: i32) -> i32 {
    a + b
}
```
"#,
        )?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        let main_content = fs::read_to_string(extract_dir.join("src/main.rs"))?;
        assert!(main_content.contains("Hello, world!"));

        let lib_content = fs::read_to_string(extract_dir.join("src/lib.rs"))?;
        assert!(lib_content.contains("pub fn add"));

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_skips_binary_marker() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        fs::write(
            &md_path,
            r#"## assets/image.png

(binary file omitted)

## src/main.rs

```rust
fn main() {}
```
"#,
        )?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        assert!(!extract_dir.join("assets/image.png").exists());
        assert!(extract_dir.join("src/main.rs").exists());

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_with_extended_fences() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        // File containing triple backticks should be wrapped in 4+ backticks
        fs::write(
            &md_path,
            r#"## README.md

````markdown
# Example

```rust
fn main() {}
```
````
"#,
        )?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        let content = fs::read_to_string(extract_dir.join("README.md"))?;
        assert!(content.contains("```rust"));

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_markdown_file_with_internal_headers() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        let readme_content = "# Title\n\n## Internal Heading\n\nSome text.";
        fs::write(
            &md_path,
            format!(
                "## docs/README.md\n\n```markdown\n{readme_content}\n```\n\n## src/main.rs\n\n```rust\nfn main() {{}}\n```\n"
            ),
        )?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        let content = fs::read_to_string(extract_dir.join("docs/README.md"))?;
        assert_eq!(content, readme_content);
        assert!(extract_dir.join("src/main.rs").exists());

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_rejects_path_traversal() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");
        let escaped_path = temp_dir.path().join("escaped.txt");

        fs::write(
            &md_path,
            r#"## ../escaped.txt

```text
malicious
```
"#,
        )?;

        let err = extract_from_markdown(&md_path, Some(&extract_dir))
            .await
            .expect_err("path traversal must fail");

        assert!(err.to_string().contains("Invalid restore path"));
        assert!(!escaped_path.exists());

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_preserves_leading_whitespace_in_filename() -> Result<()> {
        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        fs::write(
            &md_path,
            r#"##  leading.txt

```text
content
```
"#,
        )?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        let restored = extract_dir.join(" leading.txt");
        assert!(restored.exists());
        assert_eq!(fs::read_to_string(restored)?, "content");

        Ok(())
    }

    #[tokio::test]
    async fn test_extract_with_magic_header() -> Result<()> {
        use crate::writer::OUTPUT_MAGIC_HEADER;

        let temp_dir = tempdir()?;
        let md_path = temp_dir.path().join("test.md");
        let extract_dir = temp_dir.path().join("extracted");

        // Create a file with the magic header (like a real src2md output)
        let content = format!(
            r#"{}
## src/main.rs

```rust
fn main() {{
    println!("Extracted!");
}}
```
"#,
            OUTPUT_MAGIC_HEADER
        );
        fs::write(&md_path, content)?;

        extract_from_markdown(&md_path, Some(&extract_dir)).await?;

        let main_content = fs::read_to_string(extract_dir.join("src/main.rs"))?;
        assert!(main_content.contains("Extracted!"));

        Ok(())
    }
}
