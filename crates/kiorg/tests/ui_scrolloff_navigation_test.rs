#[path = "mod/ui_test_helpers.rs"]
mod ui_test_helpers;

use egui::Key;
use tempfile::tempdir;
use ui_test_helpers::{TestHarnessBuilder, create_test_files};

const TOTAL_ENTRIES: usize = 40;

fn snapshot(harness: &mut ui_test_helpers::TestHarness) -> kiorg::app::ScrollSnapshot {
    *harness
        .state()
        .scroll_state
        .as_ref()
        .expect("scroll geometry should be captured every frame")
}

/// Step the app until the scroll geometry stops moving (egui animates scroll
/// offsets over a few frames), then return the settled snapshot.
fn settle(harness: &mut ui_test_helpers::TestHarness) -> kiorg::app::ScrollSnapshot {
    let mut last = snapshot(harness);
    for _ in 0..12 {
        harness.step();
        let current = snapshot(harness);
        let stable = (current.offset_y - last.offset_y).abs() < 0.05;
        last = current;
        if stable {
            break;
        }
    }
    last
}

/// Move the selection down `steps` entries and return the settled snapshot.
fn walk_down_and_settle(
    harness: &mut ui_test_helpers::TestHarness,
    steps: usize,
) -> kiorg::app::ScrollSnapshot {
    for _ in 0..steps {
        harness.key_press(Key::J);
        harness.step();
    }
    settle(harness)
}

fn selected_index(harness: &mut ui_test_helpers::TestHarness) -> usize {
    harness.state().tab_manager.current_tab_ref().selected_index
}

/// With the default scrolloff (3), the view only pins to the end of the list
/// once fewer than three rows remain below the selection, and releases again
/// when walking back up.
#[test]
fn test_default_scrolloff_pins_tail_to_end() {
    let temp_dir = tempdir().unwrap();
    let config_dir = tempdir().unwrap();
    let paths: Vec<std::path::PathBuf> = (0..TOTAL_ENTRIES)
        .map(|i| temp_dir.path().join(format!("file_{i:03}.txt")))
        .collect();
    create_test_files(&paths);
    // No [navigation] section, so the default scrolloff (3) applies.
    std::fs::write(config_dir.path().join("config.toml"), "").unwrap();

    let mut harness = TestHarnessBuilder::new()
        .with_temp_dir(&temp_dir)
        .with_config_dir(config_dir)
        .build();

    // Walk to entry 36 (index 35): three rows still fit below it, so the view
    // stops one row short of the end of the list.
    let snap = walk_down_and_settle(&mut harness, TOTAL_ENTRIES - 5);
    assert_eq!(selected_index(&mut harness), TOTAL_ENTRIES - 5);
    let max_offset = snap.content_height - snap.viewport_height;
    assert!(
        max_offset - snap.offset_y > 10.0,
        "entry 36 should not pin the view to the end yet, gap {}",
        max_offset - snap.offset_y
    );

    // Entry 37 (index 36): only three rows exist below, so the view pins to
    // the end — and stays flush while the selection walks the last entries.
    for extra in 1..=4usize {
        let snap = walk_down_and_settle(&mut harness, 1);
        let index = TOTAL_ENTRIES - 5 + extra;
        assert_eq!(selected_index(&mut harness), index);
        let max_offset = snap.content_height - snap.viewport_height;
        assert!(
            (snap.offset_y - max_offset).abs() < 0.5,
            "entry {} should pin the view to the end (offset {}, max {})",
            index + 1,
            snap.offset_y,
            max_offset
        );
    }

    // Walking back up releases the pin and returns the view to the top.
    for _ in 0..(TOTAL_ENTRIES - 4) {
        harness.key_press(Key::K);
        harness.step();
    }
    let snap = settle(&mut harness);
    assert_eq!(selected_index(&mut harness), 3);
    assert!(
        snap.offset_y.abs() < 0.5,
        "walking back to the top should restore the view, got {}",
        snap.offset_y
    );
}

/// A configured scrolloff extends the pin region: with scrolloff = 5 the view
/// already pins to the end at entry 35, where the default (3) would not.
#[test]
fn test_configured_scrolloff_extends_the_tail_pin() {
    let temp_dir = tempdir().unwrap();
    let config_dir = tempdir().unwrap();
    let paths: Vec<std::path::PathBuf> = (0..TOTAL_ENTRIES)
        .map(|i| temp_dir.path().join(format!("file_{i:03}.txt")))
        .collect();
    create_test_files(&paths);
    std::fs::write(
        config_dir.path().join("config.toml"),
        "[navigation]\nscrolloff = 5\n",
    )
    .unwrap();

    let mut harness = TestHarnessBuilder::new()
        .with_temp_dir(&temp_dir)
        .with_config_dir(config_dir)
        .build();

    // Entry 34 (index 33): five rows still fit below it.
    let snap = walk_down_and_settle(&mut harness, TOTAL_ENTRIES - 7);
    assert_eq!(selected_index(&mut harness), TOTAL_ENTRIES - 7);
    let max_offset = snap.content_height - snap.viewport_height;
    assert!(
        max_offset - snap.offset_y > 10.0,
        "entry 34 should not pin the view to the end yet, gap {}",
        max_offset - snap.offset_y
    );

    // Entry 35 (index 34): only four rows exist below, so the view already
    // pins to the end under scrolloff = 5.
    let snap = walk_down_and_settle(&mut harness, 1);
    assert_eq!(selected_index(&mut harness), TOTAL_ENTRIES - 6);
    let max_offset = snap.content_height - snap.viewport_height;
    assert!(
        (snap.offset_y - max_offset).abs() < 0.5,
        "entry 35 should pin the view to the end under scrolloff = 5 (offset {}, max {})",
        snap.offset_y,
        max_offset
    );

    // It stays pinned through the very last entry.
    let snap = walk_down_and_settle(&mut harness, TOTAL_ENTRIES - 35);
    assert_eq!(selected_index(&mut harness), TOTAL_ENTRIES - 1);
    let max_offset = snap.content_height - snap.viewport_height;
    assert!(
        (snap.offset_y - max_offset).abs() < 0.5,
        "the last entry should keep the view pinned (offset {}, max {})",
        snap.offset_y,
        max_offset
    );
}

/// Well inside the list the view does not move at all: the selection stays
/// within the scrolloff band of the current offset.
#[test]
fn test_scrolloff_keeps_view_still_mid_list() {
    let temp_dir = tempdir().unwrap();
    let config_dir = tempdir().unwrap();
    let paths: Vec<std::path::PathBuf> = (0..TOTAL_ENTRIES)
        .map(|i| temp_dir.path().join(format!("file_{i:03}.txt")))
        .collect();
    create_test_files(&paths);
    std::fs::write(config_dir.path().join("config.toml"), "").unwrap();

    let mut harness = TestHarnessBuilder::new()
        .with_temp_dir(&temp_dir)
        .with_config_dir(config_dir)
        .build();

    let snap = walk_down_and_settle(&mut harness, 19);
    assert_eq!(selected_index(&mut harness), 19);
    assert_eq!(
        snap.offset_y, 0.0,
        "selecting entry 20 should not scroll the view"
    );
}

/// Reproduction of the bug reported by houqp on #158: with the list
/// wheel-scrolled to the bottom, clicking a visible row near the top of the
/// viewport (inside the scrolloff band) must not scroll the view — mouse
/// clicks move the selection only, vim `'scrolloff'` applies to keyboard
/// navigation and jumps, not to pointing.
#[test]
fn test_click_does_not_scroll_when_view_detached_from_selection() {
    let temp_dir = tempdir().unwrap();
    let config_dir = tempdir().unwrap();
    let paths: Vec<std::path::PathBuf> = (0..TOTAL_ENTRIES)
        .map(|i| temp_dir.path().join(format!("file_{i:03}.txt")))
        .collect();
    create_test_files(&paths);
    std::fs::write(config_dir.path().join("config.toml"), "").unwrap();

    let mut harness = TestHarnessBuilder::new()
        .with_temp_dir(&temp_dir)
        .with_config_dir(config_dir)
        .build();

    // Wheel straight to the end of the list.
    let initial = snapshot(&mut harness);
    let max_offset = initial.content_height - initial.viewport_height;
    assert!(max_offset > 0.0, "list should overflow the viewport");
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(400.0, 400.0)));
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -max_offset),
        modifiers: egui::Modifiers::default(),
        phase: egui::TouchPhase::Move,
    });
    let snapped = settle(&mut harness);
    assert!(
        (snapped.offset_y - max_offset).abs() < 0.5,
        "wheel should reach the end of the list, offset {} (max {})",
        snapped.offset_y,
        max_offset
    );

    // Click the first row of the viewport. With the view parked at the end,
    // the top three rows sit inside the scrolloff band, so the old ensure-
    // visible path used to yank the view away from the end on click.
    // Layout: banner 27 + header row + 20pt rows (empirical, matches
    // ui_navigation_test).
    let click_y =
        27.0 + kiorg::ui::style::HEADER_ROW_HEIGHT + 2.5 * kiorg::ui::file_list::ROW_HEIGHT;
    let click_pos = egui::pos2(200.0, click_y);
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::default(),
    });
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    });
    harness.step();
    harness.step();

    // Sanity check: the click must land on one of the first visible rows
    // (the view shows entries ~8..40 of the sorted list).
    let clicked = harness.state().tab_manager.current_tab_ref().selected_index;
    eprintln!("[click-jump] clicked row index: {clicked}");
    assert!(
        (7..=11).contains(&clicked),
        "click should land on one of the first visible rows, got {clicked}"
    );

    // The view must stay parked at the end.
    let snap = settle(&mut harness);
    assert!(
        (snap.offset_y - max_offset).abs() < 0.5,
        "clicking a visible row must not scroll the view, offset {} (max {})",
        snap.offset_y,
        max_offset
    );
}
