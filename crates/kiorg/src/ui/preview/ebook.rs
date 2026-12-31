//! Ebook preview module

use egui::{RichText, TextureId, Vec2, load::SizedTexture, widgets::ImageSource};
use std::borrow::Cow;
use std::collections::HashMap;

use crate::config::colors::AppColors;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{CachedEbookMeta, CachedPreviewContent, EbookMeta, metadata};
use crate::utils::preview_cache;

/// Render Ebook content
pub fn render(
    ui: &mut egui::Ui,
    ebook_meta: &EbookMeta,
    colors: &AppColors,
    available_width: f32,
    available_height: f32,
) {
    // Display ebook title
    ui.label(
        RichText::new(&ebook_meta.title)
            .color(colors.fg)
            .strong()
            .size(20.0),
    );
    ui.add_space(10.0);

    // Display cover image (centered)
    ui.vertical_centered(|ui| {
        ui.add(
            egui::Image::new(ebook_meta.cover.clone())
                .max_size(egui::vec2(available_width, available_height * 0.6))
                .maintain_aspect_ratio(true),
        );
    });
    ui.add_space(15.0);

    egui::Grid::new("epub_metadata_grid")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            // Add page count first
            super::render_metadata_row(
                ui,
                metadata::PDF_PAGE_COUNT,
                &ebook_meta.page_count.to_string(),
                colors,
            );

            // Sort keys for consistent display
            let mut sorted_keys: Vec<&String> = ebook_meta.metadata.keys().collect();
            sorted_keys.sort();

            // Display each metadata field in a table row
            for key in sorted_keys {
                if let Some(value) = ebook_meta.metadata.get(key) {
                    let display_key = super::format_metadata_key(key);
                    super::render_metadata_row(ui, &display_key, value, colors);
                }
            }
        });
}

/// Extract metadata and cover image from an ebook file and return as `PreviewContent`
pub fn extract_ebook_metadata(
    entry: DirEntryMeta,
    ctx: &egui::Context,
    available_width: Option<f32>,
) -> Result<EbookMeta, String> {
    let path = &entry.path;
    let epub = rbook::Epub::options()
        // Skip parsing the table of contents; not required here
        .skip_toc(true)
        .open(path)
        .map_err(|e| format!("Failed to open EPUB file: {e}"))?;

    // Extract epub metadata
    let metadata = create_metadata_map(&epub);
    // Get page count (count readable content items in spine)
    let page_count = epub.spine().len() as isize;

    // Decode and resize the cover image once on the worker thread so the UI
    // thread never decodes it and cached covers stay bounded to panel width.
    let decoded_cover = try_decode_cover_image(&epub, available_width);
    let (cover_source, texture_handle) = if let Some(ref img) = decoded_cover {
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color_image =
            egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_flat_samples().as_slice());
        let texture = ctx.load_texture(
            format!("epub_cover_{}", path.display()),
            color_image,
            egui::TextureOptions::default(),
        );
        let source = ImageSource::Texture(SizedTexture::from_handle(&texture));
        (source, Some(texture))
    } else {
        (
            ImageSource::Texture(SizedTexture::new(TextureId::Managed(0), Vec2::ZERO)),
            None,
        )
    };

    let meta = EbookMeta::new(
        metadata.clone(),
        cover_source,
        texture_handle,
        page_count,
        path,
    );

    // Queue cache save on shared background worker using the already-resized cover
    if let Some(cover_img) = decoded_cover {
        let title_clone = meta.title.clone();

        preview_cache::save_preview_async(move || {
            let mut png_bytes = Vec::new();
            if let Err(error) = cover_img.write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            ) {
                tracing::warn!("Failed to encode cover image to PNG for cache: {}", error);
                return;
            }

            let cache_key = preview_cache::calculate_cache_key(&entry);
            let cached_content = CachedPreviewContent::Ebook(CachedEbookMeta {
                title: title_clone,
                metadata,
                page_count,
                cache_bytes: png_bytes,
            });

            if let Err(e) = preview_cache::save_preview(&cache_key, &cached_content) {
                tracing::warn!("Failed to save ebook preview cache: {}", e);
            }
        });
    }

    Ok(meta)
}

fn create_metadata_map(epub: &rbook::Epub) -> HashMap<String, String> {
    /// Utility to group multiple metadata entries with a single join.
    #[inline]
    fn insert_joined<'a, I, S>(key: &str, metadata: &mut HashMap<String, String>, iter: I)
    where
        I: Iterator<Item = S>,
        // This avoids intermediate allocations (all strings are joined using `Vec::join`)
        S: Into<Cow<'a, str>>,
    {
        let values: Vec<_> = iter.map(Into::into).collect();

        // Avoid inserting if there are no metadata entries
        if !values.is_empty() {
            metadata.insert(key.to_string(), values.join(", "));
        }
    }

    let source = epub.metadata();
    let mut metadata = HashMap::new();

    // Insert ungrouped metadata entries
    if let Some(title) = source.title() {
        metadata.insert("title".to_string(), title.value().to_string());
    }
    if let Some(publisher) = source.publishers().next() {
        metadata.insert("publisher".to_string(), publisher.value().to_string());
    }
    if let Some(description) = source.descriptions().next() {
        metadata.insert("description".to_string(), description.value().to_string());
    }

    // Insert grouped metadata entries
    insert_joined(
        "creator",
        &mut metadata,
        source.creators().map(|creator| creator.value()),
    );
    insert_joined(
        "contributor",
        &mut metadata,
        source.contributors().map(|contributor| contributor.value()),
    );
    insert_joined(
        "language",
        &mut metadata,
        source.languages().map(|language| language.value()),
    );
    insert_joined(
        "identifier",
        &mut metadata,
        source.identifiers().map(|id| match id.scheme() {
            Some(scheme) => Cow::Owned(format!("{scheme:?}: {}", id.value())),
            None => Cow::Borrowed(id.value()),
        }),
    );
    insert_joined("tags", &mut metadata, source.tags().map(|tag| tag.value()));

    metadata
}

/// Decode and optionally downscale the EPUB cover image to `available_width`.
fn try_decode_cover_image(
    epub: &rbook::Epub,
    available_width: Option<f32>,
) -> Option<image::DynamicImage> {
    let cover_entry = epub.manifest().cover_image()?;
    let raw_bytes = cover_entry.read_bytes().ok()?;
    let mut img = image::load_from_memory(&raw_bytes).ok()?;
    if let Some(w) = available_width {
        let w_u32 = w as u32;
        if w_u32 > 0 && img.width() > w_u32 {
            let new_height = ((f64::from(w_u32) * f64::from(img.height())) / f64::from(img.width()))
                .ceil() as u32;
            img = img.resize(
                w_u32,
                new_height.max(1),
                image::imageops::FilterType::Triangle,
            );
        }
    }
    Some(img)
}
