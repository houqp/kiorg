//! Preview content modules for different file types

pub const METADATA_TBL_KEY_COL_W: f32 = 100.0;

pub mod directory;
pub mod ebook;
pub mod image;
pub mod loading;
pub mod mesh;
pub mod pdf;
pub mod plugin;
pub mod step;
pub mod stl;
pub mod tar;
pub mod text;
pub mod three_mf;
pub mod video;
pub mod zip;

use crate::app::Kiorg;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{MeshMeta, PreviewContent};
use crate::utils::preview_cache;

fn load_mesh_file(
    entry: DirEntryMeta,
    cancel: &loading::MeshCancellation,
) -> Result<MeshMeta, String> {
    match path_to_ext_info(&entry.path).as_str() {
        "stl" => stl::load(entry, cancel),
        "3mf" => three_mf::load(entry, cancel),
        "step" | "stp" => step::load(entry, cancel),
        other => Err(format!("unsupported mesh format: {other}")),
    }
}

// return extension if available, otherwise return file name
// returned values are always lowercased
pub fn path_to_ext_info(path: &std::path::Path) -> String {
    let filename = match path.file_name() {
        Some(name) => name.to_string_lossy(),
        None => return "<unknown>".into(),
    };
    // for hidden files, avoid spliting on the leading dot
    let split_name = if let Some(stripped) = filename.strip_prefix(".") {
        stripped
    } else {
        &filename[..]
    };
    let parts = split_name.split(".").collect::<Vec<&str>>();
    match parts.len() {
        0 => filename.to_lowercase(),
        1 => {
            // No extension found, return the filename as is
            filename.to_lowercase()
        }
        2 => {
            // Single extension found, return it lowercased
            parts[1].to_lowercase()
        }
        _ => {
            let last = parts[parts.len() - 1].to_lowercase();
            match last.as_str() {
                "zstd" | "gz" | "bz2" | "xz" => {
                    // Handle cases like tar.gz, tar.bz2, etc.
                    let second_last = parts[parts.len() - 2].to_lowercase();
                    if second_last != "tar" {
                        last
                    } else {
                        format!("{second_last}.{last}")
                    }
                }
                _ => last,
            }
        }
    }
}

// Macros for file extension patterns to avoid duplication
#[macro_export]
macro_rules! video_extensions {
    () => {
        "mp4" | "m4v" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "mpg" | "flv"
    };
}

#[macro_export]
macro_rules! image_extensions {
    () => {
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "bmp"
            | "webp"
            | "heic"
            | "heif"
            | "svg"
            | "ora"
            | "otb"
            | "pcx"
            | "sgi"
            | "wbmp"
            | "xbm"
            | "xpm"
    };
}

#[macro_export]
macro_rules! zip_extensions {
    () => {
        "zip" | "jar" | "war" | "ear"
    };
}

#[macro_export]
macro_rules! tar_extensions {
    () => {
        "tar" | "tgz" | "tar.gz" | "tbz" | "tbz2" | "tar.bz2"
    };
}

#[macro_export]
macro_rules! pdf_extensions {
    () => {
        "pdf"
    };
}

#[macro_export]
macro_rules! epub_extensions {
    () => {
        "epub"
    };
}

#[macro_export]
macro_rules! mesh_extensions {
    () => {
        "stl" | "3mf" | "step" | "stp"
    };
}

// Public macros for use in other modules
pub use epub_extensions;
pub use image_extensions;
pub use mesh_extensions;
pub use pdf_extensions;
pub use tar_extensions;
pub use video_extensions;
pub use zip_extensions;

#[inline]
pub fn prefix_file_name(name: &str) -> String {
    format!("📄 {name}")
}

#[inline]
pub fn prefix_dir_name(name: &str) -> String {
    format!("📁 {name}")
}

/// Format a metadata key for display by stripping prefixes like `"dc:"` and capitalizing words.
pub(crate) fn format_metadata_key(key: &str) -> String {
    let clean_key = key.rsplit(':').next().unwrap_or(key);
    clean_key
        .split(['_', '-', ' '])
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Render a standard two-column metadata grid row.
pub(crate) fn render_metadata_row(
    ui: &mut egui::Ui,
    key: &str,
    value: &str,
    colors: &crate::config::colors::AppColors,
) {
    ui.with_layout(egui::Layout::left_to_right(egui::Align::LEFT), |ui| {
        ui.set_min_width(METADATA_TBL_KEY_COL_W);
        ui.set_max_width(METADATA_TBL_KEY_COL_W);
        ui.add(egui::Label::new(egui::RichText::new(key).color(colors.fg)).wrap());
    });
    ui.add(egui::Label::new(egui::RichText::new(value).color(colors.fg)).wrap());
    ui.end_row();
}

/// Update the preview cache based on the selected file
pub fn update_selected_cache(app: &mut Kiorg, ctx: &egui::Context) {
    let tab = app.tab_manager.current_tab_ref();
    let Some(entry) = tab.selected_entry() else {
        app.pending_preview = None;
        app.preview_content = None;
        app.cached_preview_path = None;
        return;
    };
    if app.cached_preview_path.as_ref() == Some(&entry.meta.path) {
        return;
    }
    app.pending_preview = None;
    app.cached_preview_path = Some(entry.meta.path.clone());
    loading::record_selection(
        &mut app.last_preview_dispatch,
        &mut app.next_preview_run_after,
    );

    // do not cache directory list preview
    if entry.is_dir {
        loading::load_preview_async(app, entry.meta.clone(), |entry| {
            directory::read_dir_entries(&entry.path).map(PreviewContent::Directory)
        });
        return;
    }

    let cache_key = preview_cache::calculate_cache_key(&entry.meta);
    if let Some(cached) = preview_cache::load_preview(&cache_key) {
        let is_undersized_image = matches!(
            &cached,
            crate::models::preview_content::CachedPreviewContent::Image(img_meta)
                if img_meta.is_undersized_for_width(app.calculate_right_panel_width(ctx))
        );
        if is_undersized_image {
            preview_cache::delete_preview(&cache_key);
        } else {
            match cached.try_into_preview_content(ctx, &cache_key) {
                Ok(content) => {
                    app.preview_content = Some(content);
                    return;
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to load cached preview for {:?}: {}",
                        entry.meta.path,
                        e
                    );
                    preview_cache::delete_preview(&cache_key);
                }
            }
        }
    }

    // First check if any plugins can handle this file
    let plugin_result =
        if let Some(file_name) = entry.meta.path.file_name().and_then(|n| n.to_str()) {
            app.plugin_manager.get_preview_plugin_for_file(file_name)
        } else {
            None
        };
    if let Some(plugin) = plugin_result {
        let ctx_clone = ctx.clone();
        let available_width = app.calculate_right_panel_width(ctx);
        loading::load_preview_async(app, entry.meta.clone(), move |entry| {
            let result = plugin.preview(&entry.path.to_string_lossy(), available_width);
            match result {
                Ok(plugin_content) => Ok(PreviewContent::plugin_preview_from_components(
                    plugin_content,
                    &ctx_clone,
                )),
                Err(e) => Ok(PreviewContent::text(format!("Plugin error: {}", e))),
            }
        });
        return;
    }

    let ext = path_to_ext_info(&entry.meta.path);
    match ext.as_str() {
        image_extensions!() => {
            let ctx_clone = ctx.clone();
            let available_width = app.calculate_right_panel_width(ctx);
            let file_size = (!entry.is_symlink).then_some(entry.size);
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                image::read_image_with_metadata(entry, &ctx_clone, Some(available_width), file_size)
                    .map(PreviewContent::Image)
            });
        }
        video_extensions!() => {
            let ctx_clone = ctx.clone();
            let available_width = app.calculate_right_panel_width(ctx);
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                video::read_video_with_metadata(entry, &ctx_clone, Some(available_width))
                    .map(PreviewContent::Video)
            });
        }
        zip_extensions!() => {
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                zip::read_zip_entries(entry).map(PreviewContent::Zip)
            });
        }
        tar_extensions!() => {
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                tar::read_tar_entries(entry).map(PreviewContent::Tar)
            });
        }
        epub_extensions!() => {
            let ctx_clone = ctx.clone();
            let available_width = app.calculate_right_panel_width(ctx);
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                ebook::extract_ebook_metadata(entry, &ctx_clone, Some(available_width))
                    .map(PreviewContent::Ebook)
            });
        }
        pdf_extensions!() => {
            let ctx_clone = ctx.clone();
            let available_width = app.calculate_right_panel_width(ctx);
            loading::load_preview_async(app, entry.meta.clone(), move |entry| {
                pdf::extract_pdf_metadata(entry, &ctx_clone, Some(available_width))
                    .map(|(meta, _)| PreviewContent::Pdf(meta))
            });
        }
        mesh_extensions!() => {
            loading::load_mesh_preview_async(app, entry.meta.clone(), move |entry, cancel| {
                load_mesh_file(entry, cancel).map(PreviewContent::Mesh)
            });
        }
        // All other files
        _ => {
            let size = entry.size;
            if size == 0 {
                app.preview_content = Some(PreviewContent::text("Empty file".to_string()));
                return;
            }
            let font_size = ctx.global_style().text_styles[&egui::TextStyle::Monospace].size;
            text::load_async(app, entry.meta.clone(), size, font_size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_prefix_file_name_uses_nbsp() {
        let file_name = "test_file.txt";
        let prefixed_name = prefix_file_name(file_name);
        // Expected: "📄 test_file.txt" (with NBSP between icon and name)
        assert_eq!(prefixed_name, format!("📄{}test_file.txt", '\u{00A0}'));
        assert_eq!(prefixed_name.chars().nth(1), Some('\u{00A0}'));
    }

    #[test]
    fn test_prefix_dir_name_uses_nbsp() {
        let dir_name = "test_dir";
        let prefixed_name = prefix_dir_name(dir_name);
        // Expected: "📁 test_dir" (with NBSP between icon and name)
        assert_eq!(prefixed_name, format!("📁{}test_dir", '\u{00A0}'));
        assert_eq!(prefixed_name.chars().nth(1), Some('\u{00A0}'));
    }

    #[test]
    fn test_path_to_ext_info_no_extension() {
        assert_eq!(path_to_ext_info(Path::new("filename")), "filename");
        assert_eq!(path_to_ext_info(Path::new("README")), "readme");
        assert_eq!(path_to_ext_info(Path::new("Makefile")), "makefile");
    }

    #[test]
    fn test_path_to_ext_info_single_extension() {
        assert_eq!(path_to_ext_info(Path::new("file.txt")), "txt");
        assert_eq!(path_to_ext_info(Path::new("image.PNG")), "png");
        assert_eq!(path_to_ext_info(Path::new("script.py")), "py");
        assert_eq!(path_to_ext_info(Path::new("document.PDF")), "pdf");
    }

    #[test]
    fn test_path_to_ext_info_multiple_extensions() {
        assert_eq!(path_to_ext_info(Path::new("file.backup.txt")), "txt");
        assert_eq!(path_to_ext_info(Path::new("archive.tar.gz")), "tar.gz");
        assert_eq!(path_to_ext_info(Path::new("data.tar.bz2")), "tar.bz2");
        assert_eq!(path_to_ext_info(Path::new("backup.tar.xz")), "tar.xz");
        assert_eq!(path_to_ext_info(Path::new("file.tar.zstd")), "tar.zstd");
    }

    #[test]
    fn test_path_to_ext_info_compression_extensions() {
        assert_eq!(path_to_ext_info(Path::new("file.gz")), "gz");
        assert_eq!(path_to_ext_info(Path::new("file.bz2")), "bz2");
        assert_eq!(path_to_ext_info(Path::new("file.xz")), "xz");
        assert_eq!(path_to_ext_info(Path::new("file.zstd")), "zstd");
    }

    #[test]
    fn test_path_to_ext_info_hidden_files() {
        assert_eq!(path_to_ext_info(Path::new(".bashrc")), ".bashrc");
        assert_eq!(path_to_ext_info(Path::new(".gitignore")), ".gitignore");
        assert_eq!(path_to_ext_info(Path::new(".config.json")), "json");
        assert_eq!(path_to_ext_info(Path::new(".hidden.tar.gz")), "tar.gz");
    }

    #[test]
    fn test_path_to_ext_info_parent_directory() {
        assert_eq!(path_to_ext_info(Path::new("..")), "<unknown>");
    }

    #[test]
    fn test_path_to_ext_info_no_filename() {
        assert_eq!(path_to_ext_info(Path::new("")), "<unknown>");
        assert_eq!(path_to_ext_info(Path::new("/")), "<unknown>");
    }

    #[test]
    fn test_path_to_ext_info_edge_cases() {
        // File starting with dot but no extension
        assert_eq!(path_to_ext_info(Path::new(".file")), ".file");

        // Multiple dots but compression extension only
        assert_eq!(path_to_ext_info(Path::new("file.name.gz")), "gz");
        assert_eq!(path_to_ext_info(Path::new("long.file.name.bz2")), "bz2");

        // Empty extension parts
        assert_eq!(path_to_ext_info(Path::new("file.")), "");
        assert_eq!(path_to_ext_info(Path::new("file..")), "");

        // Case sensitivity
        assert_eq!(path_to_ext_info(Path::new("FILE.TXT")), "txt");
        assert_eq!(path_to_ext_info(Path::new("Archive.TAR.GZ")), "tar.gz");
    }

    #[test]
    fn test_path_to_ext_info_with_path() {
        assert_eq!(path_to_ext_info(Path::new("/path/to/file.txt")), "txt");
        assert_eq!(
            path_to_ext_info(Path::new("../relative/path/file.tar.gz")),
            "tar.gz"
        );
        assert_eq!(path_to_ext_info(Path::new("./current/dir/file")), "file");
    }

    #[test]
    fn test_path_to_ext_info_special_tar_cases() {
        // Regular tar files
        assert_eq!(path_to_ext_info(Path::new("archive.tar")), "tar");
        assert_eq!(path_to_ext_info(Path::new("backup.tgz")), "tgz");
        assert_eq!(path_to_ext_info(Path::new("data.tbz")), "tbz");
        assert_eq!(path_to_ext_info(Path::new("files.tbz2")), "tbz2");

        // Edge case: empty second-to-last part
        assert_eq!(path_to_ext_info(Path::new("file..gz")), "gz");
    }
}
