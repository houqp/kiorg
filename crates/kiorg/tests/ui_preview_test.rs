#[path = "mod/ui_test_helpers.rs"]
mod ui_test_helpers;

use egui::Key;
use kiorg::models::preview_content::{PreviewContent, metadata};
use tempfile::tempdir;
use ui_test_helpers::{
    create_harness, create_test_3mf, create_test_image, create_test_pdf, create_test_step,
    create_test_stl, create_test_tar, create_test_video, create_test_zip, wait_for_condition,
    wait_for_condition_with_timeout,
};

/// Test for text preview of regular text files
#[test]
fn test_text_file_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a text file with content
    let text_path = temp_dir.path().join("test.txt");
    std::fs::write(&text_path, "This is a test text file content").unwrap();

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the text file using J shortcut
    // Since entries are sorted by name, we can navigate to the text file
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        match harness.state().preview_content.as_ref() {
            Some(PreviewContent::Text(_)) | Some(PreviewContent::HighlightedCode { .. }) => true, // Text preview loaded
            _ => {
                harness.step(); // Continue stepping until the text preview loads
                false
            }
        }
    });

    // Check if the preview content is text and contains the expected content
    match &harness.state().preview_content {
        Some(PreviewContent::Text(text)) => {
            assert!(
                text.contains("This is a test text file content"),
                "Preview content should contain the text file content"
            );
        }
        Some(PreviewContent::HighlightedCode { job: code, .. }) => {
            assert!(
                code.text.contains("This is a test text file content"),
                "Preview content should contain the text file content"
            );
        }
        Some(other) => {
            panic!("Preview content should be Text or HighlightedCode variant, got {other:?}");
        }
        None => panic!("Preview content should not be None"),
    }
}

#[test]
fn refresh_empty_directory_clears_previous_preview() {
    let root = tempdir().unwrap();
    let path = root.path().join("only.txt");
    std::fs::write(&path, "previous selection").unwrap();
    let mut harness = create_harness(&root);
    harness.step();
    assert!(harness.state().preview_content.is_some());
    std::fs::remove_file(path).unwrap();
    harness.state_mut().refresh_entries();
    harness.step();
    assert!(harness.state().preview_content.is_none());
}

/// Test for text preview of binary files
#[test]
fn test_binary_file_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a binary file (using a simple byte array)
    let binary_path = temp_dir.path().join("binary.bin");
    let binary_data = [0x00, 0x01, 0x02, 0x03, 0xFF, 0xFE, 0xFD, 0xFC];
    std::fs::write(&binary_path, binary_data).unwrap();

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the binary file using J shortcut
    // Since entries are sorted by name, we can navigate to the binary file
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Text(_))
        )
    });

    // Check if the preview content is text and indicates it's a binary file
    match &harness.state().preview_content {
        Some(PreviewContent::Text(text)) => {
            assert!(
                text.contains("File type:") && text.contains("bytes"),
                "Preview content should indicate it's a binary file with size"
            );
        }
        Some(other) => {
            panic!("Preview content should be Text variant, got {other:?}");
        }
        None => panic!("Preview content should not be None"),
    }
}

/// Test for directory preview
#[test]
fn test_directory_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a subdirectory
    let dir_path = temp_dir.path().join("subdir");
    std::fs::create_dir(&dir_path).unwrap();

    let binary_path = dir_path.join("binary.bin");
    let binary_data = [0x00, 0x01, 0x02, 0x03, 0xFF, 0xFE, 0xFD, 0xFC];
    std::fs::write(&binary_path, binary_data).unwrap();

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the directory using J shortcut
    // Since entries are sorted by name, we can navigate to the directory
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Directory(_))
        )
    });

    // Check if the preview content is text and indicates it's a directory
    match &harness.state().preview_content {
        Some(PreviewContent::Directory(dirs)) => {
            assert!(
                dirs.iter().any(|d| d.name == "binary.bin" && !d.is_dir),
                "Preview content should show directory entries in preview"
            );
        }
        Some(other) => {
            panic!("Preview content should be Directory variant, got {other:?}");
        }
        None => panic!("Preview content should not be None"),
    }
}

/// Test for image preview
#[test]
fn test_image_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create test image
    let image_path = temp_dir.path().join("test.png");
    create_test_image(&image_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the image file using J shortcut
    // Since entries are sorted by name, we can navigate to the image file
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Image(_))
        )
    });

    // Check if the preview content is an image
    match &harness.state().preview_content {
        Some(PreviewContent::Image(image_meta)) => {
            // Verify that metadata is present
            assert!(
                !image_meta.metadata.is_empty(),
                "Image metadata should not be empty"
            );
        }
        Some(other) => {
            panic!("Preview content should be Image variant, got {other:?}");
        }
        None => panic!("Preview content should not be None"),
    }
}

/// Test for HEIC preview through the heifer decoder registered with the `image` crate
#[test]
fn test_heic_preview() {
    heifer::image_crate::register_image_decoder_hooks();
    let temp_dir = tempdir().unwrap();

    let file = std::fs::File::create(temp_dir.path().join("test.HEIC")).unwrap();
    image::DynamicImage::new_rgb8(64, 48)
        .write_with_encoder(heifer::image_crate::HeifEncoder::new(file))
        .unwrap();

    let mut harness = create_harness(&temp_dir);
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Image(_))
        )
    });

    match &harness.state().preview_content {
        Some(PreviewContent::Image(image_meta)) => assert_eq!(
            image_meta.metadata.get(metadata::IMG_DIMENSIONS),
            Some(&"64x48 pixels".to_string())
        ),
        other => panic!("Preview content should be Image variant, got {other:?}"),
    }
}

/// Test for video preview with metadata extraction
#[test]
fn test_video_file_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create test video file
    let video_path = temp_dir.path().join("test_video.mp4");
    create_test_video(&video_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Navigate to the video file
    harness.key_press(Key::J);
    harness.step();

    // Wait for video preview to load - use a longer timeout as ffmpeg might be downloading
    wait_for_condition_with_timeout(
        || {
            harness.step();
            matches!(
                harness.state().preview_content,
                Some(PreviewContent::Video(_))
            )
        },
        std::time::Duration::from_secs(10),
    );

    // Check if the preview content is video
    match &harness.state().preview_content {
        Some(PreviewContent::Video(video_meta)) => {
            // Check that basic metadata is present
            assert!(
                video_meta.title.contains("test_video.mp4"),
                "Video title should contain filename"
            );

            // check for video stream metadata extraction
            use kiorg::models::preview_content::StreamTypeMeta;

            // Allow time for async metadata loading if needed (though mock is synchronous in test)
            // Verify we have at least one input
            assert!(
                !video_meta.ffmpeg.inputs.is_empty(),
                "Should have at least one input"
            );
            let input = &video_meta.ffmpeg.inputs[0];
            // Verify Video Stream (Stream 0)
            let video_stream = &input.streams[0];
            assert_eq!(video_stream.format, "h264");
            if let StreamTypeMeta::Video(v) = &video_stream.kind {
                assert_eq!(v.fps, 30.0);
                assert_eq!(v.pix_fmt, "yuv420p");
                assert_eq!(v.width, 1920);
                assert_eq!(v.height, 1080);
            } else {
                panic!("Stream 0 should be Video, got {:?}", video_stream.kind);
            }

            // Verify Audio Stream (Stream 1)
            let audio_stream = &input.streams[1];
            assert_eq!(audio_stream.format, "aac");
            if let StreamTypeMeta::Audio(a) = &audio_stream.kind {
                assert_eq!(a.sample_rate, 44100);
                assert_eq!(a.channels, "2");
            } else {
                panic!("Stream 1 should be Audio, got {:?}", audio_stream.kind);
            }
        }
        Some(other) => {
            panic!("Preview content should be Video variant, got {other:?}");
        }
        None => panic!("Preview content should not be None"),
    }
}

/// Test for zip preview
#[test]
fn test_zip_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create test zip file
    let zip_path = temp_dir.path().join("test.zip");
    create_test_zip(&zip_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the zip file using J shortcut
    // Since entries are sorted by name, we can navigate to the zip file
    harness.key_press(Key::J);
    harness.step();

    // Try multiple steps to allow async loading to complete
    wait_for_condition(|| {
        harness.step();
        if let Some(PreviewContent::Zip(entries)) = &harness.state().preview_content {
            // Verify zip entries
            if !entries.is_empty() {
                // Check for expected files
                let file1 = entries.iter().find(|e| e.name == "file1.txt");
                let file2 = entries.iter().find(|e| e.name == "file2.txt");
                let subdir = entries.iter().find(|e| e.name == "subdir/" && e.is_dir);

                return file1.is_some() && file2.is_some() && subdir.is_some();
            }
        }
        false
    });

    // Final verification
    if let Some(PreviewContent::Zip(entries)) = &harness.state().preview_content {
        assert!(!entries.is_empty(), "Zip entries should not be empty");

        let file1 = entries.iter().find(|e| e.name == "file1.txt");
        let file2 = entries.iter().find(|e| e.name == "file2.txt");
        let subdir = entries.iter().find(|e| e.name == "subdir/" && e.is_dir);

        assert!(file1.is_some(), "file1.txt should be in the zip entries");
        assert!(file2.is_some(), "file2.txt should be in the zip entries");
        assert!(subdir.is_some(), "subdir/ should be in the zip entries");
    } else {
        panic!(
            "Preview content should eventually be Zip variant, got {:?}",
            harness.state().preview_content
        );
    }
}

/// Test for tar preview
#[test]
fn test_tar_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create test tar file
    let tar_path = temp_dir.path().join("test.tar");
    create_test_tar(&tar_path);

    // Start the harness
    let mut harness = create_harness(&temp_dir);

    // Select the tar file using J shortcut
    // Since entries are sorted by name, we can navigate to the tar file
    harness.key_press(Key::J);
    harness.step();

    // Try multiple steps to allow async loading to complete
    wait_for_condition(|| {
        harness.step();
        if let Some(PreviewContent::Tar(entries)) = &harness.state().preview_content {
            // Verify tar entries
            if !entries.is_empty() {
                // Check for expected files
                let file1 = entries.iter().find(|e| e.name == "file1.txt");
                let file2 = entries.iter().find(|e| e.name == "file2.txt");
                let subdir = entries.iter().find(|e| e.name == "subdir/" && e.is_dir);

                return file1.is_some() && file2.is_some() && subdir.is_some();
            }
        }
        false
    });

    // Final verification
    if let Some(PreviewContent::Tar(entries)) = &harness.state().preview_content {
        assert!(!entries.is_empty(), "Tar entries should not be empty");

        let file1 = entries.iter().find(|e| e.name == "file1.txt");
        let file2 = entries.iter().find(|e| e.name == "file2.txt");
        let subdir = entries.iter().find(|e| e.name == "subdir/" && e.is_dir);

        assert!(file1.is_some(), "file1.txt should be in the tar entries");
        assert!(file2.is_some(), "file2.txt should be in the tar entries");
        assert!(subdir.is_some(), "subdir/ should be in the tar entries");
    } else {
        panic!(
            "Preview content should eventually be Tar variant, got {:?}",
            harness.state().preview_content
        );
    }
}

/// Test for no preview when no file is selected
#[test]
fn test_none_preview() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create a test file
    let text_path = temp_dir.path().join("test.txt");
    std::fs::write(&text_path, "This is a test text file content").unwrap();

    // Start the harness with an empty directory (not the one with our file)
    // This ensures there are no files to select
    let empty_dir = tempdir().unwrap();
    let mut harness = create_harness(&empty_dir);

    // Step to update the preview
    harness.step();

    // Check if the preview content is None or a default "No file selected" message
    match &harness.state().preview_content {
        None => {
            // This is the expected case - no preview content
        }
        Some(PreviewContent::Text(text)) if text.contains("No file selected") => {
            // This is also acceptable - a text message indicating no selection
        }
        Some(other) => {
            panic!("Preview content should be None or a 'No file selected' message, got {other:?}");
        }
    }
}

/// Test that PDF page count is displayed in the right side panel preview
#[test]
fn test_pdf_page_count_in_preview_content() {
    let temp_dir = tempdir().unwrap();

    // Create a test PDF with 5 pages
    let page_count = 5;
    let pdf_path = temp_dir.path().join("test.pdf");
    create_test_pdf(&pdf_path, page_count);

    let mut harness = create_harness(&temp_dir);

    // Wait for PDF processing in a loop, checking for preview content
    wait_for_condition_with_timeout(
        || {
            harness.step();
            // Check if PDF preview content is loaded
            matches!(
                &harness.state().preview_content,
                Some(PreviewContent::Pdf(_))
            )
        },
        std::time::Duration::from_secs(3),
    );

    match &harness.state().preview_content {
        Some(PreviewContent::Pdf(pdf_meta)) => {
            assert_eq!(pdf_meta.page_count, page_count);
        }
        Some(PreviewContent::Ebook(_)) => {
            panic!("Expected PDF preview content, got Ebook");
        }
        Some(PreviewContent::Text(_)) => {
            panic!("PDF should not be treated as an text");
        }
        Some(PreviewContent::Loading { .. }) => {
            panic!("PDF still loading");
        }
        Some(PreviewContent::Image(_)) => {
            panic!("PDF should not be treated as an image");
        }
        _other => {
            panic!("PDF expected");
        }
    }
}

/// Test that STL files load as a mesh preview
#[test]
fn test_stl_preview() {
    let temp_dir = tempdir().unwrap();
    let stl_path = temp_dir.path().join("mesh.stl");
    create_test_stl(&stl_path);

    let mut harness = create_harness(&temp_dir);
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Mesh(_))
        )
    });

    match &harness.state().preview_content {
        Some(PreviewContent::Mesh(mesh_meta)) => {
            assert_eq!(mesh_meta.format, "STL (Binary)");
            assert_eq!(
                mesh_meta.triangle_count,
                kiorg::models::preview_content::TriangleCount::Exact(4)
            );
            assert_eq!(mesh_meta.displayed_triangles(), 4);
            assert_eq!(mesh_meta.vertices.len(), 4 * 3);
            assert!(!mesh_meta.is_truncated());
        }
        Some(other) => panic!("Preview content should be Mesh variant, got {other:?}"),
        None => panic!("Preview content should not be None"),
    }
}

/// Test that 3MF files load as a mesh preview
#[test]
fn test_3mf_preview() {
    let temp_dir = tempdir().unwrap();
    let path = temp_dir.path().join("mesh.3mf");
    create_test_3mf(&path);

    let mut harness = create_harness(&temp_dir);
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition(|| {
        harness.step();
        matches!(
            harness.state().preview_content.as_ref(),
            Some(PreviewContent::Mesh(_))
        )
    });

    match &harness.state().preview_content {
        Some(PreviewContent::Mesh(mesh_meta)) => {
            assert_eq!(mesh_meta.format, "3MF");
            assert_eq!(
                mesh_meta.triangle_count,
                kiorg::models::preview_content::TriangleCount::Exact(1)
            );
            assert_eq!(mesh_meta.vertices.len(), 3);
        }
        Some(other) => panic!("Preview content should be Mesh variant, got {other:?}"),
        None => panic!("Preview content should not be None"),
    }
}

/// Test that STEP files load as a tessellated mesh preview
#[test]
fn test_step_preview() {
    let temp_dir = tempdir().unwrap();
    let path = temp_dir.path().join("mesh.step");
    create_test_step(&path);

    let mut harness = create_harness(&temp_dir);
    harness.key_press(Key::J);
    harness.step();

    wait_for_condition_with_timeout(
        || {
            harness.step();
            matches!(
                harness.state().preview_content.as_ref(),
                Some(PreviewContent::Mesh(_))
            )
        },
        std::time::Duration::from_secs(10),
    );

    match &harness.state().preview_content {
        Some(PreviewContent::Mesh(mesh_meta)) => {
            assert_eq!(mesh_meta.format, "STEP");
            assert!(
                matches!(
                    mesh_meta.triangle_count,
                    kiorg::models::preview_content::TriangleCount::Exact(n) if n >= 12
                ),
                "expected tessellated cube, got {:?}",
                mesh_meta.triangle_count
            );
        }
        Some(other) => panic!("Preview content should be Mesh variant, got {other:?}"),
        None => panic!("Preview content should not be None"),
    }
}
