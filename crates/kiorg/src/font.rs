// Take from https://github.com/emilk/egui/discussions/1344#discussioncomment-11919481

use std::fs::read;
use std::sync::Arc;

use eframe::epaint::text::FontFamily;
use egui::{FontData, FontDefinitions};
use font_kit::{
    family_name::FamilyName, handle::Handle, properties::Properties, source::SystemSource,
};
use rayon::prelude::*;
use tracing::debug;

/// Attempt to load a system font by any of the given `family_names`, returning the first match.
fn load_font_family(system_source: &SystemSource, family_names: &[&str]) -> Option<Vec<u8>> {
    let props = Properties::new();
    for &name in family_names {
        let font_handle =
            system_source.select_best_match(&[FamilyName::Title(name.to_string())], &props);
        match font_handle {
            Ok(h) => match &h {
                Handle::Memory { bytes, .. } => {
                    debug!("Loaded {name} from memory.");
                    return Some(bytes.to_vec());
                }
                Handle::Path { path, .. } => {
                    debug!("Loaded {name} from path: {:?}", path);
                    if let Ok(data) = read(path) {
                        return Some(data);
                    }
                }
            },
            Err(e) => debug!("Could not load {}: {:?}", name, e),
        }
    }
    None
}

fn load_system_fonts(mut fonts: FontDefinitions) -> FontDefinitions {
    debug!("Attempting to load system fonts");
    let font_specs: &[(&str, &[&str])] = &[
        // load system font to render non-breaking spaces
        #[cfg(target_os = "macos")]
        ("system", &["Lucida Grande"]),
        (
            "simplified_chinese",
            &[
                "Heiti SC",
                "Songti SC",
                "Noto Sans CJK SC", // Good coverage for Simplified Chinese
                "Noto Sans SC",
                "WenQuanYi Zen Hei", // Includes both Simplified and Traditional Chinese.
                "SimSun",
                "PingFang SC",
                "Source Han Sans CN",
            ],
        ),
        ("traditional_chinese", &["Source Han Sans HK"]),
        (
            "japanese",
            &[
                "Noto Sans JP",
                "Noto Sans CJK JP",
                "Source Han Sans JP",
                "MS Gothic",
            ],
        ),
        ("korean", &["Source Han Sans KR"]),
        ("taiwanese", &["Source Han Sans TW"]),
        (
            "arabic_fonts",
            &[
                "Noto Sans Arabic",
                "Amiri",
                "Lateef",
                "Al Tarikh",
                "Segoe UI",
            ],
        ),
    ];

    let loaded: Vec<(&str, Option<Vec<u8>>)> = font_specs
        .par_iter()
        .map(|&(region, font_names)| {
            let system_source = SystemSource::new();
            (region, load_font_family(&system_source, font_names))
        })
        .collect();

    for ((region, font_data), &(_, font_names)) in loaded.into_iter().zip(font_specs.iter()) {
        if let Some(font_data) = font_data {
            debug!("Inserting font {region}");
            fonts
                .font_data
                .insert(region.to_owned(), Arc::new(FontData::from_owned(font_data)));

            fonts
                .families
                .get_mut(&FontFamily::Proportional)
                .unwrap()
                .push(region.to_owned());

            // Also add CJK fonts to Monospace family for better text preview support
            fonts
                .families
                .get_mut(&FontFamily::Monospace)
                .unwrap()
                .push(region.to_owned());
        } else {
            debug!(
                "Could not load a font for region {region}. If you experience incorrect file names, try installing one of these fonts: [{}]",
                font_names.join(", ")
            );
        }
    }

    fonts
}

/// Configure egui context with proper fonts for emoji and system font rendering
/// This function should be used consistently across the application and tests
pub fn configure_egui_fonts(ctx: &egui::Context) {
    let mut fonts = load_system_fonts(egui::FontDefinitions::default());

    // Add Nerd Fonts to both Monospace and Proportional families
    fonts.font_data.insert(
        "nerdfonts".into(),
        Arc::new(egui_nerdfonts::Variant::Regular.font_data()),
    );
    if let Some(font_keys) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        font_keys.push("nerdfonts".into());
    }
    if let Some(font_keys) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        font_keys.push("nerdfonts".into());
    }

    ctx.set_fonts(fonts);
}
