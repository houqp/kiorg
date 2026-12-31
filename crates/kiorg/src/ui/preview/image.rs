//! Image preview module

use crate::config::colors::AppColors;
use crate::models::dir_entry::DirEntryMeta;
use crate::models::preview_content::{CachedImageMeta, CachedPreviewContent, ImageMeta, metadata};
use crate::utils::preview_cache;
use egui::{Rect, RichText};
use image::{GenericImageView, ImageDecoder, ImageFormat};
use std::collections::HashMap;
use std::path::Path;

/// Render image content
pub fn render(
    ui: &mut egui::Ui,
    image_meta: &ImageMeta,
    colors: &AppColors,
    available_width: f32,
    available_height: f32,
) {
    // Display image title
    ui.label(
        RichText::new(&image_meta.title)
            .color(colors.fg)
            .strong()
            .size(20.0),
    );
    ui.add_space(10.0);

    // Display image (centered)
    ui.vertical_centered(|ui| {
        ui.add(
            image_meta
                .image
                .clone()
                .max_size(egui::vec2(available_width, available_height * 0.6))
                .maintain_aspect_ratio(true),
        );
    });
    ui.add_space(15.0);

    // Create a table for regular metadata
    ui.label(
        RichText::new("Image Metadata")
            .color(colors.fg_folder)
            .strong()
            .size(14.0),
    );
    ui.add_space(5.0);
    egui::Grid::new("image_metadata_grid")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            // Sort keys for consistent display
            let mut sorted_keys: Vec<&String> = image_meta.metadata.keys().collect();
            sorted_keys.sort();

            // Display each metadata field in a table row
            for key in sorted_keys {
                if let Some(value) = image_meta.metadata.get(key) {
                    super::render_metadata_row(ui, key, value, colors);
                }
            }
        });

    // Display EXIF data in a separate table if available
    if let Some(exif_data) = &image_meta.exif_data {
        ui.add_space(15.0);
        ui.label(
            RichText::new("EXIF Data")
                .color(colors.fg_folder)
                .strong()
                .size(14.0),
        );
        ui.add_space(5.0);
        egui::Grid::new("exif_data_grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                // Sort keys for consistent display
                let mut sorted_keys: Vec<&String> = exif_data.keys().collect::<Vec<&String>>();
                sorted_keys.sort();

                // Display each EXIF field in a table row
                for key in sorted_keys {
                    if let Some(value) = exif_data.get(key) {
                        super::render_metadata_row(ui, key, value, colors);
                    }
                }
            });
    }
}

/// Generate a URI for an image file path
#[inline]
fn image_path_to_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// Decode to sRGB: most HEIC photos are Display P3, which the `image` decoder leaves unconverted
fn decode_heif_bytes(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    let options = heifer::Options::new().with_fallback_to_coded_color(true);
    let decoded = heifer::decode_srgb_rgba8(bytes, &options)
        .map_err(|e| format!("Failed to decode image: {e}"))?;

    let (width, height) = (decoded.width, decoded.height);
    if decoded.has_alpha {
        image::RgbaImage::from_raw(width, height, decoded.data).map(Into::into)
    } else {
        image::RgbImage::from_raw(width, height, decoded.into_rgb8()).map(Into::into)
    }
    .ok_or_else(|| "Failed to decode image: unexpected size".to_string())
}

#[cfg(test)]
fn decode_heif(path: &std::path::Path) -> Result<image::DynamicImage, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("failed to open image: {e}"))?;
    decode_heif_bytes(&bytes)
}

fn parse_exif_map(
    raw: &[u8],
) -> (
    Option<HashMap<String, String>>,
    Option<image::metadata::Orientation>,
) {
    // WebP and some container EXIF chunks include a 6-byte `Exif\0\0` header
    // before the TIFF header that `kamadak-exif` expects at byte 0.
    let tiff = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
    let (fields, _) = match exif::parse_exif(tiff) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!("Failed to parse EXIF data: {e}");
            return (None, None);
        }
    };
    if fields.is_empty() {
        return (None, None);
    }
    let mut exif_map = HashMap::with_capacity(fields.len());
    let mut orientation = None;
    for field in fields {
        if field.ifd_num == exif::In::PRIMARY
            && field.tag == exif::Tag::Orientation
            && let Some(val) = field.value.get_uint(0).and_then(|v| u8::try_from(v).ok())
        {
            orientation = image::metadata::Orientation::from_exif(val);
        }
        exif_map.insert(
            format!("{}", field.tag),
            format!("{}", field.display_value()),
        );
    }
    (Some(exif_map), orientation)
}

/// Read image file, extract metadata, and create `PreviewContent`
pub fn read_image_with_metadata(
    entry: DirEntryMeta,
    ctx: &egui::Context,
    available_width: Option<f32>,
    file_size: Option<u64>,
) -> Result<ImageMeta, String> {
    // Get the filename for the title
    let title = entry
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    // Create a HashMap to store metadata
    let mut metadata = HashMap::new();

    let ext = super::path_to_ext_info(&entry.path);
    let (mut img, exif_data, img_format) = if matches!(ext.as_str(), "heic" | "heif") {
        // Read HEIC/HEIF once and extract metadata + decode from the same buffer
        let bytes = std::fs::read(&entry.path).map_err(|e| format!("failed to open image: {e}"))?;
        let (exif_data, _) = heifer::read_metadata(&bytes)
            .ok()
            .and_then(|m| m.exif)
            .as_deref()
            .map(parse_exif_map)
            .unwrap_or((None, None));
        metadata.insert(
            metadata::IMG_FILE_SIZE.to_string(),
            crate::utils::format::format_size(bytes.len() as u64, false),
        );
        metadata.insert(
            metadata::IMG_FORMAT.to_string(),
            if ext == "heic" { "HEIC" } else { "HEIF" }.to_string(),
        );
        let img = decode_heif_bytes(&bytes)?;
        (img, exif_data, None)
    } else {
        // Open the image file
        let reader = image::ImageReader::open(&entry.path)
            .map_err(|e| format!("failed to open image: {e}"))?;
        let img_format = reader.format();
        let mut decoder = reader
            .into_decoder()
            .map_err(|e| format!("failed to create decoder for image: {e}"))?;
        let exif_bytes = match decoder.exif_metadata() {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!("Failed to extract EXIF metadata: {e}");
                None
            }
        };
        let (exif_data, exif_orientation) = exif_bytes
            .as_deref()
            .map(parse_exif_map)
            .unwrap_or((None, None));
        let decoder_orientation = match decoder.orientation() {
            Ok(orientation) => orientation,
            Err(e) => {
                tracing::warn!("Failed to get image orientation: {e}");
                image::metadata::Orientation::NoTransforms
            }
        };
        let orientation = if decoder_orientation == image::metadata::Orientation::NoTransforms {
            exif_orientation.unwrap_or(image::metadata::Orientation::NoTransforms)
        } else {
            decoder_orientation
        };

        if let Some(size) =
            file_size.or_else(|| std::fs::metadata(&entry.path).ok().map(|m| m.len()))
        {
            metadata.insert(
                metadata::IMG_FILE_SIZE.to_string(),
                crate::utils::format::format_size(size, false),
            );
        }

        // Try to get format-specific information
        if let Some(format) = img_format {
            let name = match format {
                ImageFormat::Jpeg => "JPEG".to_string(),
                ImageFormat::Png => "PNG".to_string(),
                ImageFormat::Gif => "GIF".to_string(),
                ImageFormat::WebP => "WebP".to_string(),
                ImageFormat::Tiff => "TIFF".to_string(),
                ImageFormat::Bmp => "BMP".to_string(),
                ImageFormat::Ico => "ICO".to_string(),
                ImageFormat::Tga => "TGA".to_string(),
                ImageFormat::Dds => "DDS".to_string(),
                ImageFormat::Farbfeld => "Farbfeld".to_string(),
                ImageFormat::Avif => "AVIF".to_string(),
                ImageFormat::Qoi => "QOI".to_string(),
                _ => {
                    // Handle additional formats from image_extras
                    let format_str = format!("{format:?}");
                    match format_str.as_str() {
                        "Ora" => "OpenRaster".to_string(),
                        "Otb" => "OTA Bitmap".to_string(),
                        "Pcx" => "PCX".to_string(),
                        "Sgi" => "SGI".to_string(),
                        "Wbmp" => "Wireless Bitmap".to_string(),
                        "Xbm" => "X BitMap".to_string(),
                        "Xpm" => "X PixMap".to_string(),
                        "Pnm" => "PNM".to_string(),
                        _ => format_str,
                    }
                }
            };
            metadata.insert(metadata::IMG_FORMAT.to_string(), name);

            // Add format-specific metadata
            if format == ImageFormat::Gif {
                // For GIF files, use URI source to enable animation
                let uri = image_path_to_uri(&entry.path);
                // need to manually clear cache to reload the gif if there is a
                // change in content.
                //
                // ctx.forget_image(&uri) won't work because internal egui animation
                // code creates one uri per gif animation frame.
                for loader in ctx.loaders().image.lock().iter() {
                    loader.forget_all();
                }
                let meta = crate::models::preview_content::ImageMeta::from_uri(
                    title, metadata, uri, exif_data,
                );

                // Skip cache saving for GIF as requested
                return Ok(meta);
            }
        }

        let mut img = image::DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("Failed to decode image: {e}"))?;
        img.apply_orientation(orientation);
        (img, exif_data, img_format)
    };
    // Extract basic image information
    let orig_dimensions = img.dimensions();
    metadata.insert(
        metadata::IMG_DIMENSIONS.to_string(),
        format!("{}x{} pixels", orig_dimensions.0, orig_dimensions.1),
    );

    let texture_id = format!("image_{}", entry.path.display());

    // Resize for UI texture to save GPU memory (also reduces cache encode cost)
    if let Some(w) = available_width {
        let (width, height) = img.dimensions();
        // Only resize if the image is larger than the available width
        // Cast w to u32 for comparison and resizing
        let w_u32 = w as u32;
        if w_u32 > 0 && width > w_u32 {
            // Round height up so aspect-preserving resize is constrained by width
            // and reaches `w_u32` instead of `w_u32 - 1`.
            let new_height =
                ((f64::from(w_u32) * f64::from(height)) / f64::from(width)).ceil() as u32;
            img = img.resize(
                w_u32,
                new_height.max(1),
                image::imageops::FilterType::Triangle,
            );
        }
    }

    // Get color type
    metadata.insert(
        metadata::IMG_COLOR_TYPE.to_string(),
        format!("{:?}", img.color()),
    );

    // Add color depth information
    match img.color() {
        image::ColorType::Rgb8 | image::ColorType::Rgba8 => {
            metadata.insert(
                metadata::IMG_BIT_DEPTH.to_string(),
                "8 bits per channel".to_string(),
            );
        }
        image::ColorType::Rgb16 | image::ColorType::Rgba16 => {
            metadata.insert(
                metadata::IMG_BIT_DEPTH.to_string(),
                "16 bits per channel".to_string(),
            );
        }
        image::ColorType::L8 | image::ColorType::La8 => {
            metadata.insert(
                metadata::IMG_BIT_DEPTH.to_string(),
                "8 bits (grayscale)".to_string(),
            );
        }
        image::ColorType::L16 | image::ColorType::La16 => {
            metadata.insert(
                metadata::IMG_BIT_DEPTH.to_string(),
                "16 bits (grayscale)".to_string(),
            );
        }
        _ => {}
    }

    // Convert the image to RGBA8 format for egui
    let rgba8_img = img.to_rgba8();
    let resized_dimensions = rgba8_img.dimensions();
    let size = [resized_dimensions.0 as _, resized_dimensions.1 as _];
    let pixels = rgba8_img.as_flat_samples();
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, pixels.as_slice());
    let texture = ctx.load_texture(texture_id, color_image, egui::TextureOptions::default());

    // Only cache PNG/WebP on disk when downscaling cuts width by at least 2x (>=4x fewer pixels).
    let should_cache = !matches!(img_format, Some(ImageFormat::Png | ImageFormat::WebP))
        || (resized_dimensions.0 > 0
            && orig_dimensions.0 >= resized_dimensions.0.saturating_mul(2));

    if should_cache {
        let title_clone = title.clone();
        let metadata_clone = metadata.clone();
        let exif_data_clone = exif_data.clone();

        preview_cache::save_preview_async(move || {
            let mut png_bytes = Vec::new();
            if img
                .write_to(
                    &mut std::io::Cursor::new(&mut png_bytes),
                    image::ImageFormat::Png,
                )
                .is_ok()
            {
                let (cached_w, cached_h) = img.dimensions();
                let cached_content = CachedPreviewContent::Image(CachedImageMeta {
                    title: title_clone,
                    metadata: metadata_clone,
                    exif_data: exif_data_clone,
                    width: cached_w,
                    height: cached_h,
                    cache_bytes: Some(png_bytes),
                    uri: None,
                });
                let cache_key = preview_cache::calculate_cache_key(&entry);
                if let Err(e) = preview_cache::save_preview(&cache_key, &cached_content) {
                    tracing::warn!("Failed to save image preview cache: {}", e);
                }
            }
        });
    }

    let meta = crate::models::preview_content::ImageMeta::new(title, metadata, texture, exif_data);

    Ok(meta)
}

/// Render an interactive image with pan and zoom support
pub fn render_interactive(
    ui: &mut egui::Ui,
    image: &egui::Image<'static>,
    source_id: egui::Id,
    available_width: f32,
    available_height: f32,
) {
    ui.vertical_centered(|ui| {
        let default_init_height = available_height * 0.97;
        let default_init_width = available_width * 0.97;

        let (raw_img_w, raw_img_h) = if let Some(size) = image.size() {
            (size[0], size[1])
        } else if let Ok(egui::load::TexturePoll::Ready { texture }) = image.load_for_size(
            ui.ctx(),
            egui::vec2(default_init_width, default_init_height),
        ) {
            (texture.size[0], texture.size[1])
        } else {
            // early return if image hasn't been loaded
            ui.allocate_ui_with_layout(
                egui::vec2(default_init_width, default_init_height),
                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.spinner();
                },
            );
            return;
        };

        // Unique id for storing pan/zoom state per image
        let id = ui.id().with("image_pan_zoom").with(source_id);
        let mut pan = ui.ctx().data(|d| {
            d.get_temp::<egui::Vec2>(id.with("pan"))
                .unwrap_or(egui::Vec2::ZERO)
        });

        let init_zoom = || -> f32 {
            let scale_x = default_init_width / raw_img_w;
            let scale_y = default_init_height / raw_img_h;
            scale_x.min(scale_y).min(1.0)
        };
        let mut zoom = ui
            .ctx()
            .data(|d| d.get_temp::<f32>(id.with("zoom")).unwrap_or_else(init_zoom));
        let mut reset_view = false;

        egui::ScrollArea::both()
            .id_salt("image_scroll_area")
            .wheel_scroll_multiplier(egui::Vec2 { x: zoom, y: zoom })
            .show(ui, |ui| {
                // The viewport is available_width x available_height
                let viewport_size = egui::vec2(available_width, available_height);
                let response =
                    ui.allocate_response(viewport_size, egui::Sense::DRAG | egui::Sense::CLICK);
                // Double click to reset zoom and pan
                if response.double_clicked() {
                    reset_view = true;
                    return;
                }
                // detect pan through click and drag
                if response.dragged() {
                    // drag_delta is absolute value relative to view port without zoom applied
                    pan += response.drag_delta() * zoom;
                }

                // detect pan and zoom through touch pad
                ui.input(|i| {
                    // Pinch zoom: zoom_delta is a relative multiplier, not an offset
                    let zoom_delta = i.zoom_delta();
                    zoom *= zoom_delta;
                    // scroll value is absolute vlaue relative to view port without zoom applied
                    let scroll = i.smooth_scroll_delta;
                    if scroll.x.abs() > 0.0 {
                        pan.x += scroll.x * zoom;
                    }
                    if scroll.y.abs() > 0.0 {
                        pan.y += scroll.y * zoom;
                    }
                });

                // Zoomed image can be larger than the viewport
                let scaled_img_size = egui::vec2(raw_img_w, raw_img_h) * zoom;
                if scaled_img_size.x <= viewport_size.x {
                    // disable panning when image is not zoomed in
                    pan.x = 0.0;
                } else {
                    // Clamp pan so image always shows up in the view area
                    let half_width = scaled_img_size.x / 2.0;
                    pan.x = pan.x.clamp(-half_width, half_width);
                }
                if scaled_img_size.y <= viewport_size.y {
                    pan.y = 0.0;
                } else {
                    let half_height = scaled_img_size.y / 2.0;
                    pan.y = pan.y.clamp(-half_height, half_height);
                }

                // Store updated state
                ui.ctx().data_mut(|d| d.insert_temp(id.with("pan"), pan));
                ui.ctx().data_mut(|d| d.insert_temp(id.with("zoom"), zoom));

                // use from_center_size to always center image when pan is 0
                let paint_rect =
                    Rect::from_center_size(response.rect.center() + pan, scaled_img_size);
                image.paint_at(ui, paint_rect);
            });

        if reset_view {
            zoom = init_zoom();
            pan = egui::Vec2::ZERO;
            ui.ctx().data_mut(|d| d.insert_temp(id.with("pan"), pan));
            ui.ctx().data_mut(|d| d.insert_temp(id.with("zoom"), zoom));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_heif_converts_display_p3_to_srgb() {
        let pixels = image::RgbImage::from_pixel(64, 64, image::Rgb([200, 100, 100]));
        let mut heic = Vec::new();
        image::DynamicImage::from(pixels)
            .write_with_encoder(heifer::image_crate::HeifEncoder::new(&mut heic))
            .unwrap();
        // Relabel the colour primaries (the u16 after `nclx`) as Display P3 (12)
        let nclx = heic.windows(4).position(|w| w == b"nclx").unwrap();
        heic[nclx + 4..nclx + 6].copy_from_slice(&12u16.to_be_bytes());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p3.heic");
        std::fs::write(&path, heic).unwrap();

        // The same colour needs more red and less green in the smaller sRGB gamut
        let [r, g, _] = decode_heif(&path).unwrap().to_rgb8()[(32, 32)].0;
        assert!(r > 205 && g < 97, "not converted: r={r} g={g}");
    }

    #[test]
    fn test_parse_exif_map_strips_prefix_and_ignores_invalid() {
        // Minimal little-endian TIFF with 1 IFD0 entry: Orientation (0x0112) = 6 (Rotate90)
        let tiff: &[u8] = &[
            b'I', b'I', 0x2A, 0x00, // little-endian TIFF magic
            0x08, 0x00, 0x00, 0x00, // offset to IFD0 = 8
            0x01, 0x00, // 1 entry
            0x12, 0x01, // tag Orientation (0x0112)
            0x03, 0x00, // type SHORT
            0x01, 0x00, 0x00, 0x00, // count 1
            0x06, 0x00, 0x00, 0x00, // value 6 (Rotate90)
            0x00, 0x00, 0x00, 0x00, // next IFD offset = 0
        ];
        let mut with_prefix = b"Exif\0\0".to_vec();
        with_prefix.extend_from_slice(tiff);

        let (parsed, orientation) = parse_exif_map(&with_prefix);
        assert!(
            parsed
                .expect("Exif\\0\\0 prefix should be stripped")
                .contains_key("Orientation")
        );
        assert_eq!(orientation, Some(image::metadata::Orientation::Rotate90));

        assert_eq!(parse_exif_map(b"not valid exif bytes"), (None, None));
    }

    #[test]
    fn test_render_interactive_loads_uri_gif() {
        let dir = tempfile::tempdir().unwrap();
        let gif_path = dir.path().join("anim.gif");
        {
            let file = std::fs::File::create(&gif_path).unwrap();
            let mut encoder = image::codecs::gif::GifEncoder::new(file);
            let frame = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]));
            encoder.encode_frame(image::Frame::new(frame)).unwrap();
        }

        let uri = image_path_to_uri(&gif_path);
        let image = egui::Image::new(egui::widgets::ImageSource::Uri(uri.into()));
        // egui's Image::size() unconditionally returns None for URI-backed images.
        assert!(image.size().is_none());

        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);

        let mut loaded_gif_texture = false;
        let mut painted_textured_mesh = false;
        let source_id = egui::Id::new("test_uri_gif");

        for _ in 0..50 {
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                render_interactive(ui, &image, source_id, 400.0, 300.0);
            });
            if output
                .textures_delta
                .set
                .iter()
                .any(|(_, delta)| delta.image.size() == [16, 16])
            {
                loaded_gif_texture = true;
            }
            let shapes = ctx.tessellate(output.shapes, output.pixels_per_point);
            if shapes.iter().any(|cs| match &cs.primitive {
                egui::epaint::Primitive::Mesh(mesh) => {
                    mesh.texture_id != egui::TextureId::default()
                }
                egui::epaint::Primitive::Callback(_) => false,
            }) {
                painted_textured_mesh = true;
            }
            if loaded_gif_texture && painted_textured_mesh {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert!(
            loaded_gif_texture && painted_textured_mesh,
            "render_interactive should load and paint URI-backed GIF (loaded={loaded_gif_texture}, painted={painted_textured_mesh})"
        );
    }
}
