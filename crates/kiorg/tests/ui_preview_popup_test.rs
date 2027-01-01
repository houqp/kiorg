#[path = "mod/ui_test_helpers.rs"]
mod ui_test_helpers;

use egui::Key;
use kiorg::models::preview_content::PreviewContent;
use kiorg::ui::popup::PopupType;
use kiorg::ui::popup::pdf_viewer::PdfViewer;
use tempfile::tempdir;
use ui_test_helpers::{
    TestHarness, create_harness, create_test_epub, create_test_image,
    create_test_pdf_with_page_sizes, shift_modifiers, wait_for_condition,
    wait_for_condition_with_timeout,
};

/// Test that the image preview popup can be opened with the Shift+K shortcut
#[test]
fn test_image_preview_popup_shortcut() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a test image
    let image_path = temp_dir.path().join("test.png");
    create_test_image(&image_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    harness.key_press(egui::Key::J);

    // Wait for the image preview to load
    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Image(_))
        )
    });

    // Verify image preview is loaded
    match harness.state().preview_content.as_ref() {
        Some(PreviewContent::Image(_)) => {}
        other => panic!("Preview content should be Image, got {other:?}"),
    }

    // Open preview popup with Shift+K
    harness.key_press_modifiers(shift_modifiers(), Key::K);
    harness.step();

    // Verify the image viewer popup is shown
    match &harness.state().show_popup {
        Some(PopupType::Image(_)) => {}
        other => panic!("Image viewer popup should be shown after pressing Shift+K, got {other:?}"),
    }

    // Close the popup with Escape
    harness.key_press(Key::Escape);
    harness.step();

    // Verify the popup is closed
    assert!(
        harness.state().show_popup.is_none(),
        "Preview popup should be closed after pressing Escape"
    );
}

/// Test that the PDF preview popup closes when an invalid PDF file is opened
#[test]
fn test_pdf_preview_popup_error_handling() {
    let temp_dir = tempdir().unwrap();

    // Create an invalid PDF file (e.g., a text file with .pdf extension)
    let invalid_pdf_name = "invalid.pdf";
    let invalid_pdf_path = temp_dir.path().join(invalid_pdf_name);
    std::fs::write(&invalid_pdf_path, "This is not a valid PDF content.").unwrap();

    let mut harness = create_harness(&temp_dir);

    // Open preview popup with Shift+K
    harness.key_press_modifiers(shift_modifiers(), Key::K);
    harness.step();

    // Verify the PDF viewer popup is opened (even with error, it should be opened)
    assert!(
        matches!(harness.state().show_popup, Some(PopupType::Pdf(_))),
        "PDF viewer popup should be opened to display the error"
    );

    // Invalid PDFs fail on a background thread. The default one second budget can
    // expire before that result is applied, so keep the same three second floor
    // used by the other PDF preview loads.
    let success = wait_for_condition_with_timeout(
        || {
            harness.step();
            // Verify the error message is displayed in the preview content
            if let Some(PreviewContent::Text(text)) = harness.state().preview_content.as_ref() {
                text.contains("File not in PDF format or corrupted")
            } else {
                false
            }
        },
        std::time::Duration::from_secs(3),
    );
    if !success {
        panic!(
            "Preview content should be Text with error message, but got: {:?}",
            harness.state().preview_content
        );
    }
}

/// Test that the preview popup doesn't open for unsupported file types
#[test]
fn test_preview_popup_unsupported_file() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a regular text file
    let text_path = temp_dir.path().join("test.foobar");
    std::fs::write(&text_path, "This is a text file").unwrap();

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Open preview popup with Shift+K
    harness.key_press_modifiers(shift_modifiers(), Key::K);
    harness.step();

    // Verify the preview popup is NOT shown for unsupported file types
    assert!(
        harness.state().show_popup.is_none(),
        "Preview popup should not be shown for unsupported file types"
    );
}

/// Test that the EPUB preview popup correctly sets the Page Count metadata
/// This test uses EPUB files which also use `DocMeta` and are easier to create reliably
#[test]
fn test_doc_preview_popup_page_count_metadata() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a test epub file - EPUB files also use DocMeta content type
    let doc_name = "test.epub";
    let doc_path = temp_dir.path().join(doc_name);
    create_test_epub(&doc_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Wait for the document preview to load
    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Ebook(_))
        )
    });

    // Verify document preview is loaded
    match harness.state().preview_content.as_ref() {
        Some(PreviewContent::Ebook(_)) => {}
        other => panic!("Preview content should be Ebook, got {other:?}"),
    }

    // Open preview popup with Shift+K
    harness.key_press_modifiers(shift_modifiers(), Key::K);
    harness.step();

    // Verify the ebook viewer popup is shown with correct metadata
    match &harness.state().show_popup {
        Some(PopupType::Ebook(_)) => {
            // Check that the preview content has metadata set correctly
            match &harness.state().preview_content {
                Some(PreviewContent::Ebook(ebook_meta)) => {
                    // For ebook files, we don't expect page count since ebooks are reflowable
                    // Just verify that the metadata is not empty
                    assert!(
                        !ebook_meta.metadata.is_empty(),
                        "Metadata should not be empty for ebook viewer popup"
                    );
                }
                other => {
                    panic!("Preview content should be Ebook type for document file, got {other:?}");
                }
            }
        }
        other => panic!("Ebook viewer popup should be shown after pressing Shift+K, got {other:?}"),
    }

    // Close the popup
    harness.key_press(Key::Escape);
    harness.step();

    // Verify the popup is closed
    assert!(
        harness.state().show_popup.is_none(),
        "Preview popup should be closed after pressing Escape"
    );
}

/// Zoom set on one page of the preview popup stays when the page changes,
/// including when the pages have different sizes.
#[test]
fn test_pdf_preview_zoom_preserved_across_pages() {
    let temp_dir = tempdir().unwrap();
    let pdf_path = temp_dir.path().join("pages.pdf");
    // A refit on the second page would pick a different zoom than the first.
    create_test_pdf_with_page_sizes(&pdf_path, &[(144, 216), (72, 72)]);

    let mut harness = create_harness(&temp_dir);
    harness.key_press_modifiers(shift_modifiers(), Key::K);

    // The page is rendered on a background thread, and the default one second budget is close to
    // a full render even on an idle machine, so a loaded one shows the popup still loading.
    let opened = wait_for_condition_with_timeout(
        || {
            harness.step();
            displayed_pdf_zoom(&harness).is_some()
        },
        std::time::Duration::from_secs(10),
    );
    assert!(
        opened,
        "PDF popup should paint the first page, popup={:?}",
        harness.state().show_popup
    );

    let (page, first_size, fit_zoom) = displayed_pdf_zoom(&harness).unwrap();
    assert_eq!(page, 0);

    harness.event(egui::Event::Zoom(2.0));
    harness.step();

    let (page, _, zoomed) =
        displayed_pdf_zoom(&harness).expect("first page should still be painted after zoom");
    assert_eq!(page, 0);
    assert_zoom_close(zoomed, fit_zoom * 2.0);

    harness.key_press(Key::PageDown);
    harness.step();
    let (page, second_size, zoom_on_next) =
        displayed_pdf_zoom(&harness).expect("second page should be painted");
    assert_eq!(page, 1);
    assert!(
        second_size.x < first_size.x && second_size.y < first_size.y,
        "second page should render smaller than the first, {first_size:?} then {second_size:?}"
    );
    assert_zoom_close(zoom_on_next, zoomed);

    harness.key_press(Key::PageUp);
    harness.step();
    let (page, _, zoom_on_prev) =
        displayed_pdf_zoom(&harness).expect("first page should be painted again");
    assert_eq!(page, 0);
    assert_zoom_close(zoom_on_prev, zoomed);
}

fn displayed_pdf_zoom(harness: &TestHarness<'_>) -> Option<(isize, egui::Vec2, f32)> {
    let (page, texture_id, texture_size) = loaded_pdf_texture(harness)?;
    let rect = painted_texture_rect(harness, texture_id)?;
    if texture_size.x <= 0.0 || texture_size.y <= 0.0 {
        return None;
    }
    Some((page, texture_size, rect.width() / texture_size.x))
}

fn loaded_pdf_texture(harness: &TestHarness<'_>) -> Option<(isize, egui::TextureId, egui::Vec2)> {
    let PopupType::Pdf(viewer) = harness.state().show_popup.as_ref()? else {
        return None;
    };
    let PdfViewer::Loaded(content) = viewer.as_ref() else {
        return None;
    };
    let texture = content.meta._texture_handle.as_ref()?;
    let [width, height] = texture.size();
    Some((
        content.meta.current_page,
        texture.id(),
        egui::vec2(width as f32, height as f32),
    ))
}

fn painted_texture_rect(
    harness: &TestHarness<'_>,
    texture_id: egui::TextureId,
) -> Option<egui::Rect> {
    fn walk(shape: &egui::Shape, texture_id: egui::TextureId) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Rect(rect) => rect
                .brush
                .as_ref()
                .and_then(|brush| (brush.fill_texture_id == texture_id).then_some(rect.rect)),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| walk(shape, texture_id)),
            _ => None,
        }
    }

    harness
        .output()
        .shapes
        .iter()
        .find_map(|clipped| walk(&clipped.shape, texture_id))
}

fn assert_zoom_close(actual: f32, expected: f32) {
    let delta = (actual - expected).abs();
    assert!(
        delta < 0.02,
        "zoom {actual} should stay near {expected} (delta {delta})"
    );
}

#[test]
fn test_text_preview_popup_loads_full_untruncated_file() {
    let temp_dir = tempdir().unwrap();
    let rs_path = temp_dir.path().join("long_file.rs");
    let mut content = String::new();
    for i in 0..500 {
        content.push_str(&format!("let line_{i} = {i};\n"));
    }
    std::fs::write(&rs_path, &content).unwrap();

    let mut harness = create_harness(&temp_dir);

    // Wait for bounded side-panel preview to load
    let side_panel_loaded = wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::HighlightedCode { .. })
        )
    });
    assert!(side_panel_loaded, "side-panel preview should load");

    match harness.state().preview_content.as_ref() {
        Some(PreviewContent::HighlightedCode { job, truncated }) => {
            assert!(truncated, "side-panel preview should be truncated");
            assert!(job.text.contains("let line_0 = 0;"));
            assert!(!job.text.contains("let line_499 = 499;"));
            assert!(job.text.ends_with("… (preview truncated)"));
        }
        other => panic!("expected truncated HighlightedCode, got {other:?}"),
    }

    // Open the full preview popup with Shift+K and verify it loads the complete file
    harness.key_press_modifiers(shift_modifiers(), Key::K);
    harness.step();
    assert!(matches!(
        harness.state().show_popup,
        Some(PopupType::Preview)
    ));

    let full_loaded = wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::HighlightedCode {
                truncated: false,
                ..
            })
        )
    });
    assert!(
        full_loaded,
        "popup preview should load full untruncated file"
    );

    match harness.state().preview_content.as_ref() {
        Some(PreviewContent::HighlightedCode { job, truncated }) => {
            assert!(!truncated, "popup preview must not be truncated");
            assert!(job.text.contains("let line_0 = 0;"));
            assert!(job.text.contains("let line_499 = 499;"));
            assert!(!job.text.contains("preview truncated"));
        }
        other => panic!("expected full HighlightedCode in popup, got {other:?}"),
    }
}
