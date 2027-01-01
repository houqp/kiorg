//! Text preview module

use std::io::BufRead;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use egui::RichText;
use file_type::FileType;
use humansize::{BINARY, format_size};
use syntect::{
    dumps,
    highlighting::ThemeSet,
    parsing::{SyntaxReference, SyntaxSet},
};

use crate::app::Kiorg;
use crate::config::colors::AppColors;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::PreviewContent;
use crate::ui::preview::loading::load_preview_async;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(|| {
    dumps::from_uncompressed_data(yazi_prebuilt::syntaxes()).expect("Failed to load syntect syntax")
});
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

/// Render text content
pub fn render(ui: &mut egui::Ui, text: &str, colors: &AppColors) {
    ui.label(RichText::new(text).color(colors.fg));
}

const MAX_HIGHLIGHT_BYTES: usize = 48 * 1024;
const MAX_HIGHLIGHT_LINES: usize = 400;
const SNIPPET_BYTES: usize = 1000;

fn find_syntax_by_name_or_ext(path: &std::path::Path) -> Option<&'static SyntaxReference> {
    let syntaxes = &*SYNTAXES;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    if let Some(s) = syntaxes.find_syntax_by_extension(&name) {
        return Some(s);
    }

    let ext = path
        .extension()
        .map(|e| e.to_string_lossy())
        .unwrap_or_default();
    syntaxes.find_syntax_by_extension(&ext)
}

pub fn find_syntax_from_path(path: &std::path::Path) -> Option<&'static SyntaxReference> {
    if let Some(s) = find_syntax_by_name_or_ext(path) {
        return Some(s);
    }

    // detect syntax by feeding first line of the file from path
    let reader = match std::fs::File::open(path) {
        Ok(file) => std::io::BufReader::new(file),
        Err(_) => return None,
    };
    if let Some(Ok(line)) = reader.lines().next() {
        return SYNTAXES.find_syntax_by_first_line(&line);
    }
    None
}

/// Build a syntax-highlighted `LayoutJob` on any thread (e.g. background preview worker)
/// using syntect directly so the UI thread never blocks on highlighting.
fn build_highlighted_layout_job(
    text: &str,
    syntax: &SyntaxReference,
    font_size: f32,
) -> egui::text::LayoutJob {
    use egui::{Color32, FontId, TextFormat};
    use syntect::easy::HighlightLines;
    use syntect::highlighting::FontStyle;

    let theme = &THEMES.themes["base16-mocha.dark"];
    let mut highlighter = HighlightLines::new(syntax, theme);
    let mut job = egui::text::LayoutJob::default();
    let font_id = FontId::monospace(font_size);

    for line in syntect::util::LinesWithEndings::from(text) {
        if let Ok(ranges) = highlighter.highlight_line(line, &SYNTAXES) {
            for (style, piece) in ranges {
                let fg =
                    Color32::from_rgb(style.foreground.r, style.foreground.g, style.foreground.b);
                let italics = style.font_style.contains(FontStyle::ITALIC);
                let underline = if style.font_style.contains(FontStyle::UNDERLINE) {
                    egui::Stroke::new(1.0_f32, fg)
                } else {
                    egui::Stroke::NONE
                };
                job.append(
                    piece,
                    0.0,
                    TextFormat {
                        font_id: font_id.clone(),
                        color: fg,
                        italics,
                        underline,
                        ..Default::default()
                    },
                );
            }
        } else {
            job.append(
                line,
                0.0,
                TextFormat {
                    font_id: font_id.clone(),
                    color: Color32::LIGHT_GRAY,
                    ..Default::default()
                },
            );
        }
    }

    job
}

pub fn render_highlighted(ui: &mut egui::Ui, code: &Arc<egui::text::LayoutJob>) {
    let available_size = ui.available_size();
    let spacing = ui.spacing().item_spacing;
    // Wrap the label in a container with dark background for consistency across all themes
    egui::Frame::new()
        .fill(egui::Color32::from_rgb(40, 44, 52))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            // Make the frame take up all available width
            ui.set_min_width(available_size.x - 2.0 * spacing.x);
            ui.add(egui::Label::new(Arc::clone(code)).selectable(true));
        });
}

/// Render empty state when no file is selected
pub fn render_empty(ui: &mut egui::Ui, colors: &AppColors) {
    ui.label(RichText::new("No file selected").color(colors.fg));
}

/// Load text content asynchronously
pub fn load_async(app: &mut Kiorg, entry: DirEntryMeta, file_size: u64, font_size: f32) {
    load_preview_async(app, entry, move |entry| {
        // Check if file size is larger than 1MB (1,048,576 bytes)
        const MAX_PREVIEW_SIZE: u64 = 1_048_576;
        if file_size > MAX_PREVIEW_SIZE {
            let info = format!(
                "Preview disabled for files larger than {}\n\nFile size: {}",
                format_size(MAX_PREVIEW_SIZE, BINARY),
                format_size(file_size, BINARY),
            );
            return Ok(PreviewContent::text(info));
        }

        let path = &entry.path;

        if let Some(syntax) = find_syntax_by_name_or_ext(path) {
            return load_preview_text(path, syntax, font_size);
        }

        // Open once and read only the 1 KB snippet first so extensionless binary/plain
        // files don't pay for a 48 KB read; only read further if line 1 matches a shebang.
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) => return Ok(PreviewContent::text(format!("Error opening file: {e}"))),
        };
        let mut bytes = Vec::with_capacity(SNIPPET_BYTES.min(file_size as usize));
        if let Err(e) = file
            .by_ref()
            .take(SNIPPET_BYTES as u64)
            .read_to_end(&mut bytes)
        {
            return Ok(PreviewContent::text(format!("Error reading file: {e}")));
        }

        let first_line = bytes
            .split(|&b| b == b'\n')
            .next()
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .and_then(|line| match std::str::from_utf8(line) {
                Ok(text) => Some(text),
                // The 1 KB snippet can end inside a multi-byte character; keep its valid prefix.
                Err(e) if e.error_len().is_none() => {
                    std::str::from_utf8(&line[..e.valid_up_to()]).ok()
                }
                Err(_) => None,
            });
        if let Some(syntax) = first_line.and_then(|line| SYNTAXES.find_syntax_by_first_line(line)) {
            let remaining = (MAX_HIGHLIGHT_BYTES + 1).saturating_sub(bytes.len());
            if remaining > 0
                && let Err(e) = file.take(remaining as u64).read_to_end(&mut bytes)
            {
                return Ok(PreviewContent::text(format!("Error reading file: {e}")));
            }
            return highlight_prefix_bytes(&bytes, syntax, font_size);
        }

        // For other files, use the truncated preview
        try_load_utf8_from_bytes(path.clone(), file_size, &bytes)
    });
}

fn try_load_utf8_from_bytes(
    path: PathBuf,
    file_size: u64,
    bytes: &[u8],
) -> Result<PreviewContent, String> {
    let bytes_read = bytes.len().min(SNIPPET_BYTES);
    let slice = &bytes[..bytes_read];
    let content = match std::str::from_utf8(slice) {
        Ok(content) => Some(content.to_string()),
        Err(e) => {
            // Extract valid UTF-8 up to the error. If we have a substantial amount of
            // valid UTF-8 (within 4 bytes of the read length), display what we can.
            let valid_up_to = e.valid_up_to();
            if bytes_read >= 4 && valid_up_to > bytes_read - 4 {
                Some(String::from_utf8_lossy(&slice[..valid_up_to]).to_string())
            } else {
                None
            }
        }
    };

    match content {
        Some(content) => Ok(PreviewContent::text(content)),
        None => render_generic_file(path, file_size),
    }
}

/// Detect file type and return `PreviewContent` with generic file information
pub fn render_generic_file(path: PathBuf, size: u64) -> Result<PreviewContent, String> {
    // Try to detect the file type using file_type crate
    let file_type_info = match FileType::try_from_file(&path) {
        Ok(file_type) => {
            let media_types = file_type.media_types().join(", ");
            let extensions = file_type.extensions().join(", ");

            if !media_types.is_empty() {
                format!("File type: {media_types} ({extensions})")
            } else if !extensions.is_empty() {
                format!("File type: {extensions}")
            } else {
                "Unknown file type".to_string()
            }
        }
        Err(_) => "Unknown file type".to_string(),
    };

    // Return the PreviewContent directly
    Ok(PreviewContent::text(format!(
        "{}\n\n{}\n\nSize: {} bytes",
        path.as_path()
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        file_type_info,
        size
    )))
}

/// Truncate text to at most `MAX_HIGHLIGHT_LINES` lines.
fn truncate_to_max_lines(text: &str) -> (&str, bool) {
    let mut lines = 0usize;
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            lines += 1;
            if lines >= MAX_HIGHLIGHT_LINES {
                return (&text[..=idx], idx + 1 < text.len());
            }
        }
    }
    (text, false)
}

fn highlight_prefix_bytes(
    bytes: &[u8],
    syntax: &SyntaxReference,
    font_size: f32,
) -> Result<PreviewContent, String> {
    let hit_byte_cap = bytes.len() > MAX_HIGHLIGHT_BYTES;
    let bounded = if hit_byte_cap {
        &bytes[..MAX_HIGHLIGHT_BYTES]
    } else {
        bytes
    };
    let text = match std::str::from_utf8(bounded) {
        Ok(s) => s,
        Err(e) if hit_byte_cap && e.error_len().is_none() => {
            // Byte cap split a multi-byte UTF-8 sequence at the end; trim to valid prefix.
            std::str::from_utf8(&bounded[..e.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => {
            let lossy = String::from_utf8_lossy(bounded);
            let (snippet, hit_line_cap) = truncate_to_max_lines(&lossy);
            let mut out = snippet.to_string();
            if hit_byte_cap || hit_line_cap {
                out.push_str("\n… (preview truncated)");
            }
            return Ok(PreviewContent::text(out));
        }
    };
    let (snippet, hit_line_cap) = truncate_to_max_lines(text);
    let truncated = hit_byte_cap || hit_line_cap;
    let mut job = build_highlighted_layout_job(snippet, syntax, font_size);
    if truncated {
        job.append(
            "\n… (preview truncated)",
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::monospace(font_size),
                color: egui::Color32::GRAY,
                italics: true,
                ..Default::default()
            },
        );
    }
    Ok(PreviewContent::HighlightedCode {
        job: Arc::new(job),
        truncated,
    })
}

/// Load bounded text content for side-panel syntax-highlighted preview
fn load_preview_text(
    path: &std::path::Path,
    syntax: &SyntaxReference,
    font_size: f32,
) -> Result<PreviewContent, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Failed to read file: {e}"))?;
    let mut bytes = Vec::with_capacity(8192);
    file.take((MAX_HIGHLIGHT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed to read file: {e}"))?;
    highlight_prefix_bytes(&bytes, syntax, font_size)
}

/// Load full text content (used by the preview popup)
pub fn load_full_text(
    path: &std::path::Path,
    syntax: &SyntaxReference,
    font_size: f32,
) -> Result<PreviewContent, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?;
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(PreviewContent::HighlightedCode {
            job: Arc::new(build_highlighted_layout_job(text, syntax, font_size)),
            truncated: false,
        }),
        Err(_) => Ok(PreviewContent::text(
            String::from_utf8_lossy(&bytes).into_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_find_syntax_from_path_rust() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.rs")).unwrap().name,
            "Rust"
        );
    }

    #[test]
    fn test_find_syntax_from_path_javascript() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.js")).unwrap().name,
            "JavaScript (Babel)"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.mjs")).unwrap().name,
            "JavaScript (Babel)"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.cjs")).unwrap().name,
            "JavaScript (Babel)"
        );
    }

    #[test]
    fn test_find_syntax_from_path_typescript() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.ts")).unwrap().name,
            "TypeScript"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.tsx")).unwrap().name,
            "TypeScriptReact"
        );
    }

    #[test]
    fn test_find_syntax_from_path_python() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.py")).unwrap().name,
            "Python"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.pyw")).unwrap().name,
            "Python"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.pyi")).unwrap().name,
            "Python"
        );
    }

    #[test]
    fn test_find_syntax_from_path_c_cpp() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.c")).unwrap().name,
            "C"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.h")).unwrap().name,
            "Objective-C"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.cpp")).unwrap().name,
            "C++"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.cc")).unwrap().name,
            "C++"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.cxx")).unwrap().name,
            "C++"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.hpp")).unwrap().name,
            "C++"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.hxx")).unwrap().name,
            "C++"
        );
    }

    #[test]
    fn test_find_syntax_from_path_shell_scripts() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.sh")).unwrap().name,
            "Bourne Again Shell (bash)"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.bash")).unwrap().name,
            "Bourne Again Shell (bash)"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.zsh")).unwrap().name,
            "Bourne Again Shell (bash)"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.fish")).unwrap().name,
            "Fish"
        );
    }

    #[test]
    fn test_find_syntax_from_path_markup_languages() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.html")).unwrap().name,
            "HTML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.htm")).unwrap().name,
            "HTML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.xml")).unwrap().name,
            "XML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.css")).unwrap().name,
            "CSS"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.scss")).unwrap().name,
            "SCSS"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.sass")).unwrap().name,
            "Sass"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.md")).unwrap().name,
            "Markdown"
        );
    }

    #[test]
    fn test_find_syntax_from_path_config_files() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.json")).unwrap().name,
            "JSON"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.yaml")).unwrap().name,
            "YAML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.yml")).unwrap().name,
            "YAML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.toml")).unwrap().name,
            "TOML"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.ini")).unwrap().name,
            "INI"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.cfg")).unwrap().name,
            "INI"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("test.conf")).unwrap().name,
            "nginx"
        );
    }

    #[test]
    fn test_find_syntax_from_path_special_filenames() {
        assert_eq!(
            find_syntax_from_path(Path::new("Makefile")).unwrap().name,
            "Makefile"
        );
        assert_eq!(
            find_syntax_from_path(Path::new("Dockerfile")).unwrap().name,
            "Dockerfile"
        );
        assert_eq!(
            find_syntax_from_path(Path::new(".gitignore")).unwrap().name,
            "Git Ignore"
        );
        assert_eq!(
            find_syntax_from_path(Path::new(".gitmodules"))
                .unwrap()
                .name,
            "Git Config"
        );
    }

    #[test]
    fn test_find_syntax_from_path_text_files() {
        assert_eq!(
            find_syntax_from_path(Path::new("test.txt")).unwrap().name,
            "Plain Text"
        );

        // .text files are not recognized by syntect
        assert!(find_syntax_from_path(Path::new("test.text")).is_none());

        // .log files are recognized with syntax name "log"
        assert_eq!(
            find_syntax_from_path(Path::new("test.log")).unwrap().name,
            "log"
        );
    }

    #[test]
    fn test_find_syntax_from_path_unknown() {
        assert!(find_syntax_from_path(Path::new("test.unknown")).is_none());
        assert!(find_syntax_from_path(Path::new("test.xyz")).is_none());
        assert!(find_syntax_from_path(Path::new("test")).is_none());
    }

    #[test]
    fn test_find_syntax_from_first_line() {
        use std::io::Write;
        use tempfile::NamedTempFile;

        // Test Python shebang detection
        let mut python_file = NamedTempFile::new().unwrap();
        writeln!(python_file, "#!/usr/bin/env python3").unwrap();
        writeln!(python_file, "print('Hello, World!')").unwrap();
        python_file.flush().unwrap();

        let syntax = find_syntax_from_path(python_file.path());
        assert!(syntax.is_some());
        assert_eq!(syntax.unwrap().name, "Python");

        // Test shell script shebang detection
        let mut shell_file = NamedTempFile::new().unwrap();
        writeln!(shell_file, "#!/bin/bash").unwrap();
        writeln!(shell_file, "echo 'Hello, World!'").unwrap();
        shell_file.flush().unwrap();

        let syntax = find_syntax_from_path(shell_file.path());
        assert!(syntax.is_some());
        assert_eq!(syntax.unwrap().name, "Bourne Again Shell (bash)");

        // Test file that can't be opened (non-existent file)
        let non_existent_path = Path::new("/non/existent/file.unknown");
        assert!(find_syntax_from_path(non_existent_path).is_none());

        // Test empty file (no first line)
        let mut empty_file = NamedTempFile::new().unwrap();
        empty_file.flush().unwrap();

        let syntax = find_syntax_from_path(empty_file.path());
        assert!(syntax.is_none());

        // Test file with first line that doesn't match any syntax
        let mut unknown_file = NamedTempFile::new().unwrap();
        writeln!(unknown_file, "This is just some random text").unwrap();
        writeln!(unknown_file, "With no recognizable syntax").unwrap();
        unknown_file.flush().unwrap();

        let syntax = find_syntax_from_path(unknown_file.path());
        assert!(syntax.is_none());
    }

    #[test]
    fn test_build_highlighted_layout_job_preserves_text_and_multiline_state() {
        let input = "/* comment line 1\r\ncomment line 2 */\nlet answer = 42;";
        let font_size = 15.0;
        let syntax = SYNTAXES.find_syntax_by_extension("rs").unwrap();
        let job = build_highlighted_layout_job(input, syntax, font_size);

        // Exact text preservation including CRLF and missing trailing newline
        assert_eq!(job.text, input);
        assert!(!job.sections.is_empty());

        // Every section uses the requested monospace font size
        for section in &job.sections {
            assert_eq!(section.format.font_id, egui::FontId::monospace(font_size));
        }

        // Multiline block comment state carries across lines and differs from code keywords
        let color_for = |needle: &str| {
            let offset = input.find(needle).expect("needle in input");
            job.sections
                .iter()
                .find(|s| s.byte_range.start <= offset && offset < s.byte_range.end)
                .map(|s| s.format.color)
                .expect("section covering needle")
        };
        assert_eq!(color_for("comment line 1"), color_for("comment line 2"));
        assert_ne!(color_for("comment line 2"), color_for("let"));
    }

    #[test]
    fn test_preview_text_truncates_while_full_text_is_unbounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many_lines.rs");
        let mut content = String::new();
        for i in 0..500 {
            content.push_str(&format!("let v_{i} = {i};\n"));
        }
        std::fs::write(&path, &content).unwrap();

        let syntax = SYNTAXES.find_syntax_by_extension("rs").unwrap();
        let PreviewContent::HighlightedCode {
            job: preview_job,
            truncated,
        } = load_preview_text(&path, syntax, 14.0).unwrap()
        else {
            panic!("expected highlighted preview");
        };
        assert!(truncated);
        assert!(preview_job.text.contains("let v_0 = 0;"));
        assert!(!preview_job.text.contains("let v_450 = 450;"));
        assert!(preview_job.text.ends_with("… (preview truncated)"));

        // Full loader for popup must stay untruncated
        let PreviewContent::HighlightedCode {
            job: full_job,
            truncated: full_truncated,
        } = load_full_text(&path, syntax, 14.0).unwrap()
        else {
            panic!("expected full highlighted code");
        };
        assert!(!full_truncated);
        assert!(full_job.text.contains("let v_499 = 499;"));
        assert!(!full_job.text.contains("preview truncated"));

        // Byte cap splitting a multi-byte UTF-8 char must still highlight cleanly
        let mut multibyte = "é".repeat(MAX_HIGHLIGHT_BYTES / 2 + 10);
        multibyte.insert(0, 'a'); // shift boundary onto mid-character
        let PreviewContent::HighlightedCode {
            job: byte_job,
            truncated: byte_truncated,
        } = highlight_prefix_bytes(multibyte.as_bytes(), syntax, 14.0).unwrap()
        else {
            panic!("expected highlighted preview for multi-byte UTF-8 cap");
        };
        assert!(byte_truncated);
        assert!(byte_job.text.ends_with("… (preview truncated)"));
    }
}
