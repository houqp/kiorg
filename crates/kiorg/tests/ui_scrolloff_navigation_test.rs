#[path = "mod/ui_test_helpers.rs"]
mod ui_test_helpers;

use egui::Key;
use egui_kittest::kittest::Queryable;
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

/// Step the app until the scroll geometry and egui's smooth-scroll inertia
/// stop moving, then return the settled snapshot.
fn settle(harness: &mut ui_test_helpers::TestHarness) -> kiorg::app::ScrollSnapshot {
    let mut last = snapshot(harness);
    for _ in 0..20 {
        harness.step();
        let current = snapshot(harness);
        let smooth_delta = harness.ctx.input(|i| i.smooth_scroll_delta.y.abs());
        let stable = (current.offset_y - last.offset_y).abs() < 0.05 && smooth_delta < 0.05;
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

fn create_directories(parent: &tempfile::TempDir) {
    for i in 0..TOTAL_ENTRIES {
        std::fs::create_dir(parent.path().join(format!("dir_{i:03}"))).unwrap();
    }
}

#[test]
fn test_return_to_parent_reveals_selected_directory() {
    let parent = tempdir().unwrap();
    create_directories(&parent);
    let child = parent.path().join("dir_039");
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&parent).build();
    harness.state_mut().navigate_to_dir(child);
    harness.step();
    harness
        .state_mut()
        .navigate_to_dir(parent.path().to_path_buf());
    harness.step();
    let snap = settle(&mut harness);
    assert_eq!(selected_index(&mut harness), TOTAL_ENTRIES - 1);
    assert!((snap.offset_y + snap.viewport_height - snap.content_height).abs() < 0.5);
}

#[test]
fn test_click_near_bottom_keeps_row_under_pointer() {
    let parent = tempdir().unwrap();
    create_directories(&parent);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&parent).build();
    harness.get_by_label_contains("dir_031").click();
    harness.step();
    let snap = settle(&mut harness);
    assert_eq!(selected_index(&mut harness), 31);
    assert_eq!(snap.offset_y, 0.0);
}

#[test]
fn test_shrinking_viewport_preserves_keyboard_context() {
    let parent = tempdir().unwrap();
    create_directories(&parent);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&parent).build();
    let before = walk_down_and_settle(&mut harness, 20);
    assert_eq!(before.offset_y, 0.0);
    harness.set_size(egui::vec2(800.0, 400.0));
    harness.step();
    let snap = settle(&mut harness);
    // Row 20 and three context rows: 24 rows with 23 gaps.
    let bottom = 24.0 * 20.0 + 23.0 * 2.0;
    assert!(
        (snap.offset_y + snap.viewport_height - bottom).abs() < 0.5,
        "{snap:?}"
    );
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

/// Sends a raw vertical wheel delta (negative scrolls toward the end of the
/// list).
fn wheel_by(harness: &mut ui_test_helpers::TestHarness, delta_y: f32) {
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(egui::pos2(400.0, 400.0)));
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, delta_y),
        modifiers: egui::Modifiers::default(),
        phase: egui::TouchPhase::Move,
    });
}

#[test]
fn test_scroll_snaps_to_end_when_last_row_partially_revealed() {
    let temp_dir = tempdir().unwrap();
    create_directories(&temp_dir);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&temp_dir).build();

    let initial = snapshot(&mut harness);
    assert_eq!(initial.offset_y, 0.0, "list should start unscrolled");
    let max_offset = initial.content_height - initial.viewport_height;
    assert!(max_offset > 0.0, "list should overflow the viewport");

    // Scroll to 10pt short of the end (last row half-revealed): must snap flush
    // to the end rather than resting with a clipped final row.
    wheel_by(&mut harness, -(max_offset - 10.0));
    let settled = settle(&mut harness);
    assert!(
        (settled.offset_y - max_offset).abs() < 0.5,
        "scroll should settle at the end, got {} (max {max_offset})",
        settled.offset_y
    );
}

#[test]
fn test_scroll_does_not_snap_when_more_than_a_row_remains() {
    let temp_dir = tempdir().unwrap();
    create_directories(&temp_dir);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&temp_dir).build();

    let initial = snapshot(&mut harness);
    let max_offset = initial.content_height - initial.viewport_height;

    let target = max_offset - 40.0;
    wheel_by(&mut harness, -target);
    let settled = settle(&mut harness);
    assert!(
        (settled.offset_y - target).abs() < 2.0,
        "mid-list scroll must not snap, got {} (expected {target})",
        settled.offset_y
    );
}

#[test]
fn test_repeated_upward_deltas_escape_the_end_snap() {
    let temp_dir = tempdir().unwrap();
    create_directories(&temp_dir);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&temp_dir).build();

    let initial = snapshot(&mut harness);
    let max_offset = initial.content_height - initial.viewport_height;

    wheel_by(&mut harness, -max_offset);
    let settled = settle(&mut harness);
    assert!(
        (settled.offset_y - max_offset).abs() < 0.5,
        "expected to reach the end, got {} (max {max_offset})",
        settled.offset_y
    );

    let delta = 5.0;
    let nudge_steps = 5;
    for _ in 0..nudge_steps {
        wheel_by(&mut harness, delta);
        settle(&mut harness);
    }

    let escaped = snapshot(&mut harness).offset_y;
    let expected = max_offset - delta * nudge_steps as f32;
    assert!(
        escaped < max_offset - 20.0,
        "upward nudges must escape the end snap, got {escaped} (max {max_offset})"
    );
    assert!(
        (escaped - expected).abs() < 6.0,
        "upward nudges should accumulate, got {escaped} (expected ~{expected})"
    );
}

#[test]
fn test_immediate_upward_reversal_after_snap_does_not_pull_back() {
    let temp_dir = tempdir().unwrap();
    create_directories(&temp_dir);
    let mut harness = TestHarnessBuilder::new().with_temp_dir(&temp_dir).build();

    let initial = snapshot(&mut harness);
    let max_offset = initial.content_height - initial.viewport_height;

    // Position 24pt from the end (outside the 20pt snap window).
    wheel_by(&mut harness, -(max_offset - 24.0));
    let before = settle(&mut harness);
    assert!(
        (max_offset - before.offset_y - 24.0).abs() < 2.0,
        "expected to start ~24pt from end, got remainder {}",
        max_offset - before.offset_y
    );

    // Small downward nudge enters the snap window, immediately followed by an
    // upward nudge on the very next frame without settling in between.
    wheel_by(&mut harness, -5.0);
    harness.step();
    wheel_by(&mut harness, 5.0);
    harness.step();

    let settled = settle(&mut harness);
    assert!(
        (settled.offset_y - (max_offset - 5.0)).abs() < 1.0,
        "immediate upward reversal should stay at max_offset - 5, got {} (max {max_offset})",
        settled.offset_y
    );
}
