//! HEIF/HEIC preview plugin for kiorg
//!
//! This plugin uses heifer (pure Rust) to decode HEIF/HEIC images and render them as PNG previews.

use kiorg_plugin::{
    Component, ImageComponent, ImageFormat, ImageSource, PluginCapabilities, PluginHandler,
    PluginMetadata, PluginResponse, PreviewCapability, TableComponent, TitleComponent,
};
use std::fs::File;
use std::io::{BufReader, Cursor, Seek, SeekFrom};

struct HeifPlugin {
    metadata: PluginMetadata,
}

struct HeifData {
    filename: String,
    png_data: Vec<u8>,
    metadata_rows: Vec<Vec<String>>,
}

impl PluginHandler for HeifPlugin {
    fn on_preview(&mut self, path: &str, available_width: f32) -> PluginResponse {
        match self.process_heif(path, Some(available_width)) {
            Ok(data) => PluginResponse::Preview {
                components: vec![
                    Component::Title(TitleComponent {
                        text: data.filename,
                    }),
                    Component::Image(ImageComponent {
                        source: ImageSource::Bytes {
                            format: ImageFormat::Png,
                            data: data.png_data,
                            uid: path.to_string(),
                        },
                        interactive: false,
                    }),
                    Component::Table(TableComponent {
                        headers: None,
                        rows: data.metadata_rows,
                    }),
                ],
            },
            Err(e) => PluginResponse::Error {
                message: format!("Failed to process HEIF file: {e}"),
            },
        }
    }

    fn on_preview_popup(&mut self, path: &str, _available_width: f32) -> PluginResponse {
        match self.process_heif(path, None) {
            Ok(data) => PluginResponse::Preview {
                components: vec![Component::Image(ImageComponent {
                    source: ImageSource::Bytes {
                        format: ImageFormat::Png,
                        data: data.png_data,
                        uid: path.to_string(),
                    },
                    interactive: true,
                })],
            },
            Err(e) => PluginResponse::Error {
                message: format!("Failed to process HEIF file for popup: {e}"),
            },
        }
    }

    fn metadata(&self) -> PluginMetadata {
        self.metadata.clone()
    }
}

impl HeifPlugin {
    fn process_heif(
        &self,
        path: &str,
        available_width: Option<f32>,
    ) -> Result<HeifData, Box<dyn std::error::Error>> {
        let mut reader = BufReader::new(File::open(path)?);
        let decode_opts = heifer::Options::new().with_fallback_to_coded_color(true);

        let decoded = match available_width {
            Some(width) => {
                let max_width = if width.is_finite() && width >= 1.0 {
                    width as u32
                } else {
                    1
                };
                let preview_opts =
                    heifer::PreviewOptions::new(max_width, 0).with_decode_options(decode_opts);
                heifer::decode_reader_preview_rgba8(&mut reader, &preview_opts)?
            }
            None => heifer::decode_reader_srgb_rgba8(&mut reader, &decode_opts)?,
        };

        let dynamic_image = if decoded.has_alpha {
            let buffer = image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.data)
                .ok_or("Failed to create RGBA image buffer")?;
            image::DynamicImage::ImageRgba8(buffer)
        } else {
            let (width, height) = (decoded.width, decoded.height);
            let rgb = decoded.into_rgb8();
            let buffer = image::RgbImage::from_raw(width, height, rgb)
                .ok_or("Failed to create RGB image buffer")?;
            image::DynamicImage::ImageRgb8(buffer)
        };

        // Encode to PNG
        let mut png_data = Vec::new();
        let mut cursor = Cursor::new(&mut png_data);
        dynamic_image.write_to(&mut cursor, image::ImageFormat::Png)?;

        // Collect metadata table rows for the preview pane (unused in popup).
        // Failures here are non-fatal so an already-encoded preview is never discarded.
        let mut metadata_rows = Vec::new();
        if available_width.is_some() {
            if let Some(info) = reader
                .seek(SeekFrom::Start(0))
                .ok()
                .and_then(|_| heifer::read_info_reader(&mut reader).ok())
            {
                metadata_rows.push(vec!["Width".to_string(), info.width.to_string()]);
                metadata_rows.push(vec!["Height".to_string(), info.height.to_string()]);
                metadata_rows.push(vec![
                    "Color Space".to_string(),
                    if info.has_alpha { "RGBA" } else { "RGB" }.to_string(),
                ]);
                metadata_rows.push(vec!["Bit Depth".to_string(), info.bit_depth.to_string()]);
            }

            if let Some(exif_data) = reader
                .seek(SeekFrom::Start(0))
                .ok()
                .and_then(|_| heifer::read_metadata_reader(&mut reader).ok())
                .and_then(|meta| meta.exif)
            {
                if let Ok((exif_fields, _)) = exif::parse_exif(&exif_data) {
                    for field in &exif_fields {
                        metadata_rows.push(vec![
                            field.tag.to_string(),
                            field.display_value().with_unit(field).to_string(),
                        ]);
                    }
                } else {
                    metadata_rows.push(vec![
                        "EXIF Metadata".to_string(),
                        "Failed to parse EXIF data".to_string(),
                    ]);
                }
            }
        }

        let filename = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("HEIF Preview")
            .to_string();

        Ok(HeifData {
            filename,
            png_data,
            metadata_rows,
        })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    HeifPlugin {
        metadata: PluginMetadata {
            name: env!("CARGO_PKG_NAME").to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            description: "HEIF/HEIC image preview plugin".to_string(),
            homepage: None,
            capabilities: PluginCapabilities {
                preview: Some(PreviewCapability {
                    file_pattern: r"(?i)\.(heif|heic)$".to_string(),
                }),
            },
        },
    }
    .run();
    Ok(())
}
