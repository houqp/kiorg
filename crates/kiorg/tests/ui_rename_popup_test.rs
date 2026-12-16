#[path = "mod/ui_test_helpers.rs"]
mod ui_test_helpers;

use egui::Key;
use tempfile::tempdir;
use ui_test_helpers::{create_harness, create_test_files};

/// Test that the rename popup works correctly
#[test]
fn test_rename_popup() {
    // Create a temporary directory for testing
    let temp_dir = tempdir().unwrap();

    // Create test files
    let test_files = create_test_files(&[
        temp_dir.path().join("file1.txt"),
        temp_dir.path().join("file2.txt"),
        temp_dir.path().join("file3.txt"),
    ]);

    let mut harness = create_harness(&temp_dir);

    // Move down to select file2.txt (index 1)
    harness.key_press(Key::J);
    harness.step();

    // Verify initial selection
    assert_eq!(
        harness.state().tab_manager.current_tab_ref().selected_index,
        1,
        "Initial selection should be at index 1 (file2.txt)"
    );

    // Press 'r' to start renaming
    harness.key_press(Key::R);
    harness.step();

    // Verify inline rename is active with the correct filename
    {
        let rename = harness
            .state()
            .inline_rename
            .as_ref()
            .expect("Inline rename should be active");
        assert_eq!(
            rename.new_name, "file2.txt",
            "Rename should contain the current filename"
        );
    }

    // Simulate text input for the new name (replaces stem selection)
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("file2_renamed".to_string()));
    harness.step();

    // Press Enter to confirm rename
    harness.key_press(Key::Enter);
    harness.step();

    // Verify inline rename is cleared
    assert!(
        harness.state().inline_rename.is_none(),
        "Inline rename should be cleared after confirming"
    );

    // Verify the file was renamed
    assert!(test_files[0].exists(), "file1.txt should still exist");
    assert!(!test_files[1].exists(), "file2.txt should no longer exist");
    assert!(
        temp_dir.path().join("file2_renamed.txt").exists(),
        "file2_renamed.txt should exist"
    );

    // Verify UI list is updated
    {
        let tab = harness.state().tab_manager.current_tab_ref();
        assert!(
            !tab.entries.iter().any(|e| e.name == "file2.txt"),
            "UI entry list should not contain file2.txt after rename"
        );
        assert!(
            tab.entries.iter().any(|e| e.name == "file2_renamed.txt"),
            "UI entry list should contain file2_renamed.txt after rename"
        );
    }

    // Test canceling the rename popup
    // Select file3.txt
    harness.key_press(Key::J);
    harness.step();

    // Press 'r' to start renaming
    harness.key_press(Key::R);
    harness.step();

    // Verify inline rename is active with the correct filename
    {
        let rename = harness
            .state()
            .inline_rename
            .as_ref()
            .expect("Inline rename should be active");
        assert_eq!(
            rename.new_name, "file3.txt",
            "Rename should contain the current filename"
        );
    }

    // Simulate text input for the new name
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("_should_not_rename.txt".to_string()));
    harness.step();

    // Press Escape to cancel rename
    harness.key_press(Key::Escape);
    harness.step();

    // Verify inline rename is cleared
    assert!(
        harness.state().inline_rename.is_none(),
        "Inline rename should be cleared after canceling"
    );

    // Verify the file was NOT renamed
    assert!(test_files[2].exists(), "file3.txt should still exist");
    assert!(
        !temp_dir.path().join("file3_should_not_rename.txt").exists(),
        "file3_should_not_rename.txt should NOT exist"
    );

    // Verify UI list is not changed
    {
        let tab = harness.state().tab_manager.current_tab_ref();
        assert!(
            tab.entries.iter().any(|e| e.name == "file3.txt"),
            "UI entry list should still contain file3.txt after canceled rename"
        );
    }
}

/// A slash must not be sent to the filesystem. `Path::join` treats it as a
/// directory boundary, which either reports the parent as missing or moves the
/// entry into that directory. The rename popup stays open so the name can be fixed.
#[test]
fn test_rename_rejects_slash_and_keeps_popup() {
    let temp_dir = tempdir().unwrap();
    let source = temp_dir.path().join("file1.txt");
    create_test_files(&[source.clone(), temp_dir.path().join("subdir")]);

    let mut harness = create_harness(&temp_dir);

    harness.key_press(Key::J);
    harness.step();

    harness.key_press(Key::R);
    harness.step();
    assert_eq!(
        harness
            .state()
            .inline_rename
            .as_ref()
            .unwrap()
            .original_name,
        "file1.txt"
    );

    // Replaces the selected stem, producing "subdir/renamed.txt".
    harness
        .input_mut()
        .events
        .push(egui::Event::Text("subdir/renamed".to_string()));
    harness.step();

    harness.key_press(Key::Enter);
    harness.step();

    assert!(
        source.exists(),
        "file1.txt should still exist after a rejected rename"
    );
    assert!(
        !temp_dir.path().join("subdir").join("renamed.txt").exists(),
        "slash must not move the file into subdir"
    );

    {
        let rename = harness
            .state()
            .inline_rename
            .as_ref()
            .expect("Rename popup should stay open after an invalid name");
        assert_eq!(rename.new_name, "subdir/renamed.txt");
    }

    let captions = harness.state().toasts.captions();
    assert!(
        captions.iter().any(|caption| {
            caption.contains("'/'") && caption.contains("not allowed") && caption.contains("Remove")
        }),
        "Error should name the invalid character and how to fix it, got {captions:?}"
    );

    // The following frame refocuses the field and must not dismiss the popup.
    harness.step();
    assert!(
        harness.state().inline_rename.is_some(),
        "Rename popup should stay open after the error is shown"
    );

    harness
        .input_mut()
        .events
        .push(egui::Event::Text("corrected".to_string()));
    harness.step();
    harness.key_press(Key::Enter);
    harness.step();

    assert!(harness.state().inline_rename.is_none());
    assert!(!source.exists());
    assert!(temp_dir.path().join("corrected.txt").is_file());
}

#[test]
fn test_rename_follows_entry_after_refresh_reorder() {
    let temp_dir = tempdir().unwrap();
    let file1 = temp_dir.path().join("file1.txt");
    let file2 = temp_dir.path().join("file2.txt");
    create_test_files(&[file1.clone(), file2.clone()]);

    let mut harness = create_harness(&temp_dir);

    // Select file2.txt (index 1) and start inline rename.
    harness.key_press(Key::J);
    harness.step();
    harness.key_press(Key::R);
    harness.step();
    assert_eq!(
        harness
            .state()
            .inline_rename
            .as_ref()
            .unwrap()
            .original_path,
        file2
    );

    // Externally add file0.txt and refresh so file2.txt moves to index 2 while file1.txt takes index 1.
    let file0 = temp_dir.path().join("file0.txt");
    create_test_files(std::slice::from_ref(&file0));
    harness.state_mut().refresh_entries();
    harness.step();

    assert!(harness.state().inline_rename.is_some());
    assert_eq!(
        harness.state().tab_manager.current_tab_ref().selected_index,
        2,
        "Selection should follow the renamed entry after refresh"
    );

    harness
        .input_mut()
        .events
        .push(egui::Event::Text("file2_renamed".to_string()));
    harness.step();
    harness.key_press(Key::Enter);
    harness.step();

    assert!(harness.state().inline_rename.is_none());
    assert!(file0.is_file(), "file0.txt must not be touched");
    assert!(file1.is_file(), "file1.txt must not be renamed by mistake");
    assert!(!file2.exists(), "file2.txt should have been renamed");
    assert!(temp_dir.path().join("file2_renamed.txt").is_file());
}

#[test]
fn test_rename_cancels_when_target_deleted_on_refresh() {
    let temp_dir = tempdir().unwrap();
    let file1 = temp_dir.path().join("file1.txt");
    let file2 = temp_dir.path().join("file2.txt");
    create_test_files(&[file1.clone(), file2.clone()]);

    let mut harness = create_harness(&temp_dir);

    // Select the last entry (file2.txt, index 1) and start inline rename.
    harness.key_press(Key::J);
    harness.step();
    harness.key_press(Key::R);
    harness.step();
    assert!(harness.state().inline_rename.is_some());

    // Delete file2.txt externally and refresh so the old row index no longer exists.
    std::fs::remove_file(&file2).unwrap();
    harness.state_mut().refresh_entries();
    harness.step();

    assert!(
        harness.state().inline_rename.is_none(),
        "Inline rename should cancel when its target entry disappears"
    );
    assert!(file1.is_file());

    // Normal keyboard shortcuts should work again (e.g. pressing 'r' starts renaming file1.txt).
    harness.key_press(Key::R);
    harness.step();
    assert_eq!(
        harness
            .state()
            .inline_rename
            .as_ref()
            .expect("Keyboard shortcuts should be active after rename is cancelled")
            .original_path,
        file1
    );
}
