use egui::Ui;
use std::path::PathBuf;

use crate::app::Clipboard;
use crate::app::Kiorg;
use crate::app::ScrollSnapshot;
use crate::config;
use crate::config::SortPreference;
use crate::ui::file_list::{self, ROW_HEIGHT, TableHeaderParams};
use crate::ui::popup::PopupType;
use crate::utils::file_operations;

fn new_unique_path_name_for_paste(
    path: &std::path::Path,
    current_path: &std::path::Path,
) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut new_path = current_path.join(name);

    // Handle duplicate names
    let mut counter = 1;
    while new_path.exists() {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        new_path = current_path.join(format!("{stem}_{counter}{ext}"));
        counter += 1;
    }

    new_path
}

/// Handles clipboard paste operations (copy/cut)
/// Returns true if any operation was performed
pub fn handle_clipboard_operations(
    clipboard: &mut Option<Clipboard>,
    current_path: &std::path::Path,
    action_history: &mut crate::models::action_history::TabActionHistory,
    toasts: &mut crate::ui::egui_notify::Toasts,
) -> bool {
    match clipboard.take() {
        Some(Clipboard::Copy(paths)) => {
            let mut copy_operations = Vec::new();

            paths.iter().for_each(|path| {
                let new_path = new_unique_path_name_for_paste(path, current_path);
                // Handle copying differently based on whether it's a file or directory
                if path.is_dir() {
                    if let Err(e) = file_operations::copy_dir_recursively(path, &new_path) {
                        toasts.error(format!(
                            "Failed to copy directory {} to {}: {e}",
                            path.to_string_lossy(),
                            new_path.to_string_lossy()
                        ));
                    } else {
                        // Record successful copy operation
                        copy_operations.push(crate::models::action_history::CopyOperation {
                            source_path: path.clone(),
                            target_path: new_path,
                        });
                    }
                    return;
                }

                if let Err(e) = std::fs::copy(path, &new_path) {
                    toasts.error(format!(
                        "Failed to copy file {} to {}: {e}",
                        path.to_string_lossy(),
                        new_path.to_string_lossy()
                    ));
                } else {
                    // Record successful copy operation
                    copy_operations.push(crate::models::action_history::CopyOperation {
                        source_path: path.clone(),
                        target_path: new_path,
                    });
                }
            });

            // Record operations if any operations succeeded
            if !copy_operations.is_empty() {
                action_history.add_action(crate::models::action_history::ActionType::Copy {
                    operations: copy_operations,
                });
            }
        }
        Some(Clipboard::Cut(paths)) => {
            let mut move_operations = Vec::new();

            paths.iter().for_each(|path| {
                let new_path = new_unique_path_name_for_paste(path, current_path);
                if let Err(e) = file_operations::omni_rename(path, &new_path) {
                    toasts.error(format!(
                        "Failed to move {} to {}: {e}",
                        path.to_string_lossy(),
                        new_path.to_string_lossy()
                    ));
                } else {
                    // Record successful move operation
                    move_operations.push(crate::models::action_history::MoveOperation {
                        source_path: path.clone(),
                        target_path: new_path,
                    });
                }
            });

            // Record operations if any operations succeeded
            if !move_operations.is_empty() {
                action_history.add_action(crate::models::action_history::ActionType::Move {
                    operations: move_operations,
                });
            }
        }
        _ => return false, // No clipboard operation to perform
    }

    true
}

/// Returns the scroll offset that keeps `scrolloff` context rows visible on
/// both sides of the selected row, vim `'scrolloff'` style.
///
/// The selection must stay inside a band of offsets: at least `scrolloff`
/// rows may sit above it, and the viewport must show at least `scrolloff`
/// rows beneath it. Clamping the current offset into that band (and then
/// into `[0, max_offset]`) degrades gracefully at the list boundaries —
/// near the top or the bottom the view pins to the boundary, and when the
/// scrolloff band is taller than the viewport the selected row is kept
/// centered — so no per-direction special cases are needed.
fn scrolloff_target(
    current_offset: f32,
    filtered_index: usize,
    spaced_row_height: f32,
    spacing_y: f32,
    viewport_height: f32,
    total_rows: usize,
    scrolloff: usize,
) -> f32 {
    let max_offset = (spaced_row_height * total_rows as f32 - spacing_y - viewport_height).max(0.0);
    if max_offset <= 0.0 {
        // The whole list fits in the viewport, nothing to scroll.
        return 0.0;
    }

    // Offset upper bound: at least `scrolloff` rows above the selection.
    // Offset lower bound: at least `scrolloff` rows below the selection.
    let top_bound = filtered_index.saturating_sub(scrolloff) as f32 * spaced_row_height;
    let bottom_bound = (((filtered_index + 1 + scrolloff) as f32 * spaced_row_height)
        - spacing_y
        - viewport_height)
        .max(0.0);

    let target = if bottom_bound <= top_bound {
        current_offset.clamp(bottom_bound, top_bound)
    } else {
        // The scrolloff band is taller than the viewport: keep the selected
        // row centered, which is how vim degrades a huge `'scrolloff'`.
        let row_height = spaced_row_height - spacing_y;
        filtered_index as f32 * spaced_row_height - (viewport_height - row_height) / 2.0
    };
    target.clamp(0.0, max_offset)
}

/// Returns the scroll offset that aligns the end of the list with the bottom
/// of the viewport, if the previous frame revealed the last row only partially.
///
/// Continuous scrolling can stop with the final row clipped by the bottom
/// edge, which reads as "end of list" even though a fraction of a row is still
/// unscrolled. When less than one row of scroll remains, the scroll should
/// snap to the end so the last entry is always shown in full.
fn scroll_end_snap_target(snapshot: ScrollSnapshot, spaced_row_height: f32) -> Option<f32> {
    if !snapshot.moved_toward_end {
        // Only arm while scrolling toward the end: a small upward delta near
        // the bottom stays inside the snap window, and without this gate the
        // next frame would pull the offset back, trapping repeated upward
        // nudges.
        return None;
    }
    let max_offset = snapshot.content_height - snapshot.viewport_height;
    if max_offset <= 0.0 {
        // The whole list fits in the viewport, nothing to scroll.
        return None;
    }
    let remainder = max_offset - snapshot.offset_y;
    (remainder > 0.0 && remainder < spaced_row_height).then_some(max_offset)
}

/// Enum to represent actions triggered by the context menu.
#[derive(Clone, Copy, PartialEq)]
enum ContextMenuAction {
    None,
    Add,
    Paste,
    Rename,
    Delete,
    Copy,
    Cut,
    BulkDelete, // New action for bulk deletion
    OpenWith,   // New action for opening with custom command
}

/// Helper function to build the context menu items and return the chosen action.
/// Takes a boolean indicating if pasting is possible, if a file is selected, and if there are marked entries.
fn show_context_menu(
    ui: &mut Ui,
    can_paste: bool,
    has_selection: bool,
    has_marked_entries: bool,
) -> ContextMenuAction {
    let mut action = ContextMenuAction::None;

    if ui.button("Add new file/directory").clicked() {
        action = ContextMenuAction::Add;
        ui.close();
    }

    // File operations - only enabled when a file is selected
    ui.separator();

    if ui
        .add_enabled(has_selection, egui::Button::new("Rename"))
        .clicked()
    {
        action = ContextMenuAction::Rename;
        ui.close();
    }

    // Show bulk delete option when there are marked entries
    if has_marked_entries {
        // TODO: do we need to add enabled
        if ui.button("Delete all marked items").clicked() {
            action = ContextMenuAction::BulkDelete;
            ui.close();
        }
    } else if ui
        .add_enabled(has_selection, egui::Button::new("Delete"))
        .clicked()
    {
        action = ContextMenuAction::Delete;
        ui.close();
    }

    // Add "Open with" option - enabled for both files and directories
    if ui
        .add_enabled(has_selection, egui::Button::new("Open with..."))
        .clicked()
    {
        action = ContextMenuAction::OpenWith;
        ui.close();
    }

    ui.separator();

    if ui
        .add_enabled(has_selection, egui::Button::new("Copy"))
        .clicked()
    {
        action = ContextMenuAction::Copy;
        ui.close();
    }

    if ui
        .add_enabled(has_selection, egui::Button::new("Cut"))
        .clicked()
    {
        action = ContextMenuAction::Cut;
        ui.close();
    }

    // Use the passed boolean directly
    if ui
        .add_enabled(can_paste, egui::Button::new("Paste"))
        .clicked()
    {
        action = ContextMenuAction::Paste;
        ui.close();
    }

    action
}

/// Draws the center panel content.
pub fn draw(app: &mut Kiorg, ui: &mut Ui, width: f32, height: f32) {
    handle_file_drop(ui.ctx(), app);

    // --- State variables to capture changes from UI closures ---
    let mut new_selected_index = None; // For selection changes captured from the row click
    let mut sort_requested = None; // For sort changes captured from the header click
    let mut file_list_response = None; // To store the response for the background context menu
    let mut context_menu_action = ContextMenuAction::None; // To store the action from any context menu
    let mut double_clicked_path: Option<PathBuf> = None; // To store the path of a double-clicked entry
    let mut drag_started_source: Option<PathBuf> = None; // To store an item (file or directory) that started being dragged
    let mut drop_target_folder: Option<PathBuf> = None; // To store the folder where a file was dropped

    // Extract inline rename state to avoid borrow conflicts in the closure
    let mut inline_rename_name: Option<String> =
        app.inline_rename.as_ref().map(|r| r.new_name.clone());
    let inline_rename_path: Option<PathBuf> =
        app.inline_rename.as_ref().map(|r| r.original_path.clone());
    let mut inline_rename_confirm = false;
    let mut inline_rename_cancel = false;

    // prepare drag and drop state
    let is_drag_active = app.is_dragging();
    let primary_pointer_released = ui.ctx().input(|i| i.pointer.primary_released());

    ui.vertical(|ui| {
        ui.set_min_width(width);
        ui.set_max_width(width);
        ui.set_min_height(height);
        ui.set_max_height(height);

        let mut header_params = TableHeaderParams {
            colors: &app.colors,
            sort_column: &app.tab_manager.sort_column,
            sort_order: &app.tab_manager.sort_order,
            on_sort: &mut |column| {
                sort_requested = Some(column);
            },
        };
        let header_resp = file_list::draw_table_header(ui, &mut header_params);

        // --- Draw Scrollable File List within its own container for context menu ---
        let available_height = crate::ui::clamp_height(height - header_resp.rect.height());
        let scroll_area_id = ui.id().with("center_panel_list_scroll");

        // Use a containing layout for the scroll area to capture interactions
        let inner_response = ui
            .vertical(|ui| {
                // Get cached filtered entries or compute them if cache is empty
                // Get the current tab reference for reading
                let tab_ref = app.tab_manager.current_tab_ref();
                let filtered_indices = tab_ref.get_cached_filtered_entries();
                if let Some(ref rename_path) = inline_rename_path
                    && !filtered_indices
                        .iter()
                        .any(|&idx| tab_ref.entries[idx].meta.path == *rename_path)
                {
                    inline_rename_cancel = true;
                }

                ui.set_min_height(available_height);
                ui.set_max_height(available_height); // Constrain the inner vertical area

                let mut scroll_area = egui::ScrollArea::vertical()
                    .id_salt(scroll_area_id) // Use id_salt for stable ID
                    .auto_shrink([false; 2])
                    .max_height(available_height); // Use available_height

                let total_rows = filtered_indices.len();

                let ui_spacing = ui.spacing().item_spacing.y;
                let spaced_row_height = ROW_HEIGHT + ui_spacing;

                // If the previous frame left the last row only partially
                // revealed while scrolling toward the end, complete the
                // scroll. Runs before selection handling so an explicit scroll
                // request can still override it; upward scrolling disarms the
                // snap so small upward deltas near the bottom still escape it.
                if let Some(snapshot) = app.scroll_state
                    && let Some(max_offset) = scroll_end_snap_target(snapshot, spaced_row_height)
                {
                    scroll_area = scroll_area.vertical_scroll_offset(max_offset);
                }

                if app.ensure_selected_visible
                    && let Some(snapshot) = app.scroll_state
                    && let Some(index) = filtered_indices
                        .iter()
                        .position(|&i| i == tab_ref.selected_index)
                {
                    scroll_area = scroll_area.vertical_scroll_offset(scrolloff_target(
                        snapshot.offset_y,
                        index,
                        spaced_row_height,
                        ui_spacing,
                        snapshot.viewport_height,
                        total_rows,
                        app.config.scrolloff(),
                    ));
                }

                let current_dragged_file = app.get_dragged_file().map(|p| p.to_path_buf());
                // Draw the rows within the scroll area
                let scroll_out =
                    scroll_area.show_rows(ui, ROW_HEIGHT, total_rows, |scroll_ui, row_range| {
                        // Calculate width considering potential scrollbar
                        // Use available_width which accounts for parent layouts and scrollbars automatically
                        let available_width = scroll_ui.available_width();
                        scroll_ui.set_min_width(available_width);

                        if filtered_indices.is_empty() {
                            scroll_ui.label("No matching entries found.");
                            return;
                        }
                        app.scroll_range = Some(row_range.clone());
                        let selection_range = tab_ref.get_range_selection_range();

                        for row_index in row_range {
                            // Get the entry and original index for the current visible row from the filtered list
                            let original_index = filtered_indices[row_index];
                            let entry = &tab_ref.entries[original_index];

                            let is_selected = original_index == tab_ref.selected_index;

                            // Check if this entry is in the range selection range
                            let is_in_range_selection = if let Some((start, end)) = selection_range
                            {
                                original_index >= start && original_index <= end
                            } else {
                                false
                            };
                            let is_marked = tab_ref.marked_entries.contains(&entry.meta.path)
                                || is_in_range_selection;

                            let being_opened = match app.files_being_opened.get(&entry.meta.path) {
                                Some(signal) => {
                                    if signal.load(std::sync::atomic::Ordering::Relaxed) {
                                        true
                                    } else {
                                        // trim hashmap to keep it lean
                                        app.files_being_opened.remove(&entry.meta.path);
                                        false
                                    }
                                }
                                None => false,
                            };

                            // Check if this entry is in the clipboard as a cut or copy operation
                            let (is_in_cut_clipboard, is_in_copy_clipboard) = match &app.clipboard {
                                Some(Clipboard::Cut(paths)) if paths.contains(&entry.meta.path) => {
                                    (true, false)
                                }
                                Some(Clipboard::Copy(paths))
                                    if paths.contains(&entry.meta.path) =>
                                {
                                    (false, true)
                                }
                                _ => (false, false),
                            };

                            // Check if this entry is being dragged or is a drag target
                            let is_drag_source = is_drag_active
                                && current_dragged_file
                                    .as_ref()
                                    .map(|dragged| dragged == &entry.meta.path)
                                    .unwrap_or(false);

                            // Draw the row and get its response
                            let row_response = file_list::draw_entry_row(
                                scroll_ui,
                                file_list::EntryRowParams {
                                    entry,
                                    is_selected,
                                    colors: &app.colors,
                                    is_marked,
                                    is_bookmarked: app.bookmarks.contains(&entry.meta.path),
                                    is_being_opened: being_opened,
                                    is_in_cut_clipboard,
                                    is_in_copy_clipboard,
                                    is_drag_source,
                                    is_drag_active,
                                },
                            );

                            // Draw inline rename TextEdit overlay if this row is being renamed
                            if inline_rename_path.as_deref() == Some(entry.meta.path.as_path())
                                && let Some(ref mut rename_name) = inline_rename_name
                            {
                                let (name_rect, name_width) =
                                    file_list::name_column_rect(row_response.rect);
                                scroll_ui.painter().rect_filled(
                                    name_rect,
                                    0.0,
                                    app.colors.bg_selected,
                                );

                                let mut child_ui =
                                    scroll_ui.new_child(egui::UiBuilder::new().max_rect(name_rect));
                                child_ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                child_ui.style_mut().spacing.button_padding = egui::vec2(0.0, 0.0);

                                let font_id = egui::FontId::proportional(14.0);
                                let te_id = egui::Id::new("inline_rename_textedit");

                                let name_color = if is_in_cut_clipboard {
                                    app.colors.error
                                } else if is_in_copy_clipboard {
                                    app.colors.success
                                } else if entry.is_dir {
                                    app.colors.fg_folder
                                } else {
                                    app.colors.fg
                                };

                                let te = egui::TextEdit::singleline(rename_name)
                                    .id(te_id)
                                    .frame(egui::Frame::NONE)
                                    .margin(egui::Margin {
                                        left: 0,
                                        right: 0,
                                        top: 2,
                                        bottom: 2,
                                    })
                                    .desired_width(name_width)
                                    .font(font_id)
                                    .text_color(name_color);

                                child_ui.visuals_mut().selection.bg_fill =
                                    app.colors.highlight.gamma_multiply(0.4);

                                let te_response = child_ui.add(te);

                                if te_response.lost_focus() {
                                    if scroll_ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                        inline_rename_confirm = true;
                                    } else {
                                        inline_rename_cancel = true;
                                    }
                                } else if !te_response.has_focus() {
                                    te_response.request_focus();
                                    let stem_len = crate::ui::rename::editable_stem(rename_name)
                                        .chars()
                                        .count();
                                    if let Some(mut state) =
                                        egui::TextEdit::load_state(scroll_ui.ctx(), te_id)
                                    {
                                        state.cursor.set_char_range(Some(
                                            egui::text_selection::CCursorRange::two(
                                                egui::text::CCursor::new(0),
                                                egui::text::CCursor::new(stem_len),
                                            ),
                                        ));
                                        state.store(scroll_ui.ctx(), te_id);
                                    }
                                }
                            }

                            // Check for clicks to update selection state (captured outside)
                            if row_response.clicked() {
                                new_selected_index = Some(original_index);
                            }
                            // double_clicked() and clicked() return true at the same time
                            if row_response.double_clicked() {
                                // Check for double-clicks to navigate or open files
                                double_clicked_path = Some(entry.meta.path.clone());
                            } else if row_response.drag_started() {
                                // Start dragging files or directories
                                drag_started_source = Some(entry.meta.path.clone());
                            } else if is_drag_active
                            && !is_drag_source
                            && entry.is_dir
                            && primary_pointer_released
                            // Handle drop onto folders - check if mouse was released over this entry
                            && row_response.hovered()
                            {
                                drop_target_folder = Some(entry.meta.path.clone());
                            }

                            // --- Add Context Menu for Rows ---
                            row_response.context_menu(|menu_ui| {
                                new_selected_index = Some(original_index);
                                // Capture the action, don't perform it yet
                                // Pass only the necessary booleans, not the whole app
                                let has_marked_entries = !tab_ref.marked_entries.is_empty();
                                context_menu_action = show_context_menu(
                                    menu_ui,
                                    app.clipboard.is_some(),
                                    true,
                                    has_marked_entries,
                                );
                            });
                        } // End row loop
                    }); // End show_rows

                // Retry with measured geometry after directory changes or resizes.
                let viewport_height = scroll_out.inner_rect.height();
                if let Some(previous) = app.scroll_state {
                    app.ensure_selected_visible =
                        (previous.viewport_height - viewport_height).abs() > f32::EPSILON;
                }
                if app.ensure_selected_visible {
                    ui.ctx().request_repaint();
                }
                // Remember this frame's scroll geometry so the next frame can
                // align the end of the list (see `scroll_end_snap_target`).
                let scroll_offset_y = scroll_out.state.offset.y;
                let moved_toward_end = app
                    .scroll_state
                    .is_some_and(|prev| scroll_offset_y > prev.offset_y);
                app.scroll_state = Some(ScrollSnapshot {
                    offset_y: scroll_offset_y,
                    content_height: scroll_out.content_size.y,
                    viewport_height,
                    moved_toward_end,
                });
            })
            .response; // End inner ui.vertical and get its response

        // Store the response of the inner container for context menu handling outside
        file_list_response = Some(inner_response);
    }); // End of main ui.vertical closure. All borrows of `app` inside are released here.

    // Write back inline rename state
    if let Some(ref mut rename) = app.inline_rename
        && let Some(name) = inline_rename_name
    {
        rename.new_name = name;
    }
    if inline_rename_confirm {
        app.confirm_rename();
    } else if inline_rename_cancel {
        app.cancel_rename();
    }

    // --- Context Menu Logic for Background Area (using the stored response) ---
    if let Some(response) = file_list_response {
        response.context_menu(|menu_ui| {
            // Capture the action, don't perform it yet
            // Pass only the necessary booleans, not the whole app
            // For background context menu, no file is selected
            let has_marked_entries = !app.tab_manager.current_tab_ref().marked_entries.is_empty();
            context_menu_action = show_context_menu(
                menu_ui,
                app.clipboard.is_some(),
                false, // No file is selected in background context menu
                has_marked_entries,
            );
        });
    }

    // --- Apply state changes captured from the UI closures AFTER drawing ---

    // Handle selection change captured from the row closure
    // NOTE: important to update the index before handle the context menu action
    // so it's acting on the current selected entry
    if let Some(index) = new_selected_index {
        app.set_selection(index);
    }

    // Handle double-click navigation or file opening
    if let Some(path) = double_clicked_path {
        if path.is_dir() {
            app.navigate_to_dir(path);
        } else if path.is_file() {
            app.open_file(path);
        }
    }

    if let Some(item_path) = drag_started_source {
        app.start_drag(item_path);
    }

    if primary_pointer_released {
        if let Some(target_folder) = drop_target_folder {
            app.move_dragged_item_to_folder(target_folder);
        }
        app.end_drag();
        ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
    }

    if app.is_dragging() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }

    // Handle context menu action captured from closures
    match context_menu_action {
        ContextMenuAction::Add => {
            app.show_popup = Some(PopupType::AddEntry(String::new()));
        }
        ContextMenuAction::Paste => {
            let current_tab = app.tab_manager.current_tab_mut();
            if handle_clipboard_operations(
                &mut app.clipboard,
                &current_tab.current_path,
                &mut current_tab.action_history,
                &mut app.toasts,
            ) {
                // Clear marked entries after successful paste operation
                app.tab_manager.current_tab_mut().marked_entries.clear();
                app.refresh_entries();
            }
        }
        ContextMenuAction::Rename => {
            app.rename_selected_entry();
        }
        ContextMenuAction::Delete => {
            app.delete_selected_entry();
        }
        ContextMenuAction::BulkDelete => {
            // Same as Delete, but explicitly for marked entries
            app.delete_selected_entry();
        }
        ContextMenuAction::Copy => {
            app.copy_selected_entries();
        }
        ContextMenuAction::Cut => {
            app.cut_selected_entries();
        }
        ContextMenuAction::OpenWith => {
            // Show the open with popup with an empty command string
            let tab = app.tab_manager.current_tab_ref();
            if let Some(_selected_entry) = tab.selected_entry() {
                // Now works for both files and directories
                app.show_popup = Some(PopupType::OpenWith);
            }
        }
        ContextMenuAction::None => {} // Do nothing
    }

    // Handle sort request captured from the header closure
    if let Some(column) = sort_requested {
        // Borrow app mutably here - should be fine as UI closure is finished
        app.tab_manager.toggle_sort(column);
        // Save sort preferences - requires immutable borrows followed by mutable config load/save
        app.config.sort_preference = Some(SortPreference {
            column: app.tab_manager.sort_column,
            order: app.tab_manager.sort_order,
        });
        // Re-borrow immutably for save path
        if let Err(e) =
            config::save_config_with_override(&app.config, app.config_dir_override.as_deref())
        {
            app.toasts
                .error(format!("Failed to save sort preferences: {e}"));
        }
    }
}

fn handle_file_drop(ctx: &egui::Context, app: &mut Kiorg) {
    ctx.input(|i| {
        if !i.raw.dropped_files.is_empty() {
            let mut dropped_paths = Vec::new();

            for dropped_file in &i.raw.dropped_files {
                let file_path = if let Some(path) = &dropped_file.path {
                    path
                } else {
                    continue;
                };
                dropped_paths.push(file_path.clone());
            }

            if !dropped_paths.is_empty() {
                app.show_popup = Some(PopupType::FileDrop(dropped_paths));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use tempfile::tempdir;

    /// 40 rows of 20pt + 3pt spacing: content 917pt, viewport 751pt, max
    /// offset 166pt. `current` mirrors the offset before the selection moved.
    fn scrolloff(
        current: f32,
        filtered_index: usize,
        viewport_height: f32,
        scrolloff_rows: usize,
    ) -> f32 {
        scrolloff_target(
            current,
            filtered_index,
            23.0,
            3.0,
            viewport_height,
            40,
            scrolloff_rows,
        )
    }

    #[test]
    fn test_scrolloff_mid_list_does_not_move() {
        // Selection well inside the band: nothing to do.
        assert_eq!(scrolloff(0.0, 20, 751.0, 3), 0.0);
        assert_eq!(scrolloff(120.0, 20, 751.0, 3), 120.0);
    }

    #[test]
    fn test_scrolloff_keeps_rows_below_selection() {
        // Walking down: the band's lower bound scrolls just enough to keep
        // three rows visible below the selection (one row per step).
        assert_eq!(scrolloff(0.0, 29, 751.0, 3), 5.0);
        assert_eq!(scrolloff(5.0, 30, 751.0, 3), 28.0);
        assert_eq!(scrolloff(28.0, 31, 751.0, 3), 51.0);
    }

    #[test]
    fn test_scrolloff_pins_to_end_when_tail_cannot_fill_scrolloff() {
        // Selecting entry 37 of 40: only three rows exist below, so the view
        // pins to the end of the list — entries 38-40 all visible, handle
        // flush with the bottom of the track.
        assert_eq!(scrolloff(143.0, 36, 751.0, 3), 166.0);
        assert_eq!(scrolloff(166.0, 37, 751.0, 3), 166.0);
        assert_eq!(scrolloff(166.0, 39, 751.0, 3), 166.0);
        // One row earlier the view stops one row short of the end.
        assert_eq!(scrolloff(143.0, 35, 751.0, 3), 143.0);
    }

    #[test]
    fn test_scrolloff_keeps_rows_above_selection() {
        // Walking up: the band's upper bound scrolls just enough to keep
        // three rows visible above the selection.
        assert_eq!(scrolloff(166.0, 10, 751.0, 3), 161.0);
        // At the very top the view returns fully to the start.
        assert_eq!(scrolloff(166.0, 2, 751.0, 3), 0.0);
    }

    #[test]
    fn test_scrolloff_zero_only_keeps_selection_visible() {
        // scrolloff = 0: the view follows just enough to keep the selection
        // inside the viewport, vim's default-off behavior.
        assert_eq!(scrolloff(0.0, 20, 751.0, 0), 0.0);
        assert_eq!(scrolloff(100.0, 37, 751.0, 0), 120.0);
    }

    #[test]
    fn test_scrolloff_centers_selection_when_band_does_not_fit() {
        // Viewport (100pt, ~4 rows) smaller than the scrolloff band
        // (2 * 3 + 1 = 7 rows): keep the selected row centered.
        assert_eq!(scrolloff(400.0, 20, 100.0, 3), 420.0);
        // The centering target is still clamped to the list boundaries.
        assert_eq!(scrolloff(400.0, 0, 100.0, 3), 0.0);
        assert_eq!(scrolloff(400.0, 39, 100.0, 3), 817.0);
    }

    #[test]
    fn test_scrolloff_whole_list_fits_viewport() {
        // 40 rows fit in a 1000pt viewport: nothing to scroll.
        assert_eq!(scrolloff(120.0, 20, 1000.0, 3), 0.0);
    }

    fn snapshot(
        offset_y: f32,
        content_height: f32,
        viewport_height: f32,
        moved_toward_end: bool,
    ) -> ScrollSnapshot {
        ScrollSnapshot {
            offset_y,
            content_height,
            viewport_height,
            moved_toward_end,
        }
    }

    #[test]
    fn test_scroll_end_snap_target_snaps_when_last_row_partially_revealed() {
        // 60 rows of 20pt + 3pt spacing: content 1397pt, viewport 700pt,
        // max offset 697pt. Parked half a row short of the end.
        let snap = snapshot(685.0, 1397.0, 700.0, true);
        assert_eq!(
            scroll_end_snap_target(snap, 23.0),
            Some(697.0),
            "a partially revealed last row should snap to the end"
        );
    }

    #[test]
    fn test_scroll_end_snap_target_no_snap_when_scrolling_upward() {
        // A small upward delta near the bottom stays inside the snap window;
        // without the motion gate the next frame would pull the offset back
        // to the end and trap repeated upward nudges.
        let snap = snapshot(692.0, 1397.0, 700.0, false);
        assert_eq!(
            scroll_end_snap_target(snap, 23.0),
            None,
            "upward scrolling must not snap"
        );
    }

    #[test]
    fn test_scroll_end_snap_target_no_snap_with_more_than_a_row_remaining() {
        let snap = snapshot(600.0, 1397.0, 700.0, true);
        assert_eq!(
            scroll_end_snap_target(snap, 23.0),
            None,
            "mid-list positions must not snap"
        );
    }

    #[test]
    fn test_scroll_end_snap_target_no_snap_when_already_at_end() {
        let snap = snapshot(697.0, 1397.0, 700.0, true);
        assert_eq!(scroll_end_snap_target(snap, 23.0), None);
    }

    #[test]
    fn test_scroll_end_snap_target_no_snap_when_list_fits_viewport() {
        let snap = snapshot(0.0, 500.0, 700.0, true);
        assert_eq!(scroll_end_snap_target(snap, 23.0), None);
    }

    #[test]
    fn test_scroll_end_snap_target_no_snap_on_transient_overshoot() {
        // The offset can transiently exceed the max until egui clamps it.
        let snap = snapshot(750.0, 1397.0, 700.0, true);
        assert_eq!(scroll_end_snap_target(snap, 23.0), None);
    }

    fn create_test_files(dir: &std::path::Path, count: usize) {
        for i in 0..count {
            std::fs::write(dir.join(format!("file_{i:03}.txt")), "x").unwrap();
        }
    }

    fn build_harness<'a>(
        temp_dir: &'a tempfile::TempDir,
        config_dir: &'a tempfile::TempDir,
    ) -> Harness<'a, Kiorg> {
        Harness::builder()
            .with_size(egui::vec2(800.0, 800.0))
            .with_max_steps(20)
            .build_eframe(|cc| {
                Kiorg::new(
                    cc,
                    Some(temp_dir.path().to_path_buf()),
                    Some(config_dir.path().to_path_buf()),
                )
                .expect("failed to create Kiorg app")
            })
    }

    /// Sends a raw vertical wheel delta (negative scrolls toward the end of
    /// the list).
    fn wheel_by(harness: &mut Harness<'_, Kiorg>, delta_y: f32) {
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

    /// Steps until the scroll offset stops changing (egui delivers wheel
    /// deltas across frames via its scroll inertia animation).
    fn step_until_scroll_settles(harness: &mut Harness<'_, Kiorg>, max_steps: usize) -> f32 {
        let mut last = harness
            .state()
            .scroll_state
            .expect("scroll state recorded")
            .offset_y;
        for _ in 0..max_steps {
            harness.step();
            let current = harness
                .state()
                .scroll_state
                .expect("scroll state recorded")
                .offset_y;
            if (current - last).abs() < 0.5 {
                return current;
            }
            last = current;
        }
        last
    }

    #[test]
    fn test_scroll_snaps_to_end_when_last_row_partially_revealed() {
        let temp_dir = tempdir().unwrap();
        let config_dir = tempdir().unwrap();
        create_test_files(temp_dir.path(), 40);

        let mut harness = build_harness(&temp_dir, &config_dir);
        harness.step();

        let initial = harness.state().scroll_state.expect("scroll state recorded");
        assert_eq!(initial.offset_y, 0.0, "list should start unscrolled");
        let max_offset = initial.content_height - initial.viewport_height;
        assert!(max_offset > 0.0, "list should overflow the viewport");

        // Stop scrolling with only a fraction of a row left: the last row is
        // cut off by the bottom edge, which used to persist as a stable state.
        // egui delivers the wheel delta across frames (scroll inertia), so
        // step until the stored state first becomes a "last row partially
        // revealed" one; without the snap it would persist there.
        let peek_offset = max_offset - 10.0;
        wheel_by(&mut harness, -peek_offset);

        let mut peek_remainder = None;
        for _ in 0..15 {
            harness.step();
            let snapshot = harness.state().scroll_state.expect("scroll state recorded");
            let remainder = max_offset - snapshot.offset_y;
            if remainder > 0.0 && remainder < 23.0 {
                peek_remainder = Some(remainder);
                break;
            }
            assert!(
                remainder >= 23.0,
                "scroll stopped short of the target without snapping, remainder {remainder}"
            );
        }
        peek_remainder.expect("scroll never reached the partially revealed state");

        // The following frames must complete the scroll on their own.
        let settled = step_until_scroll_settles(&mut harness, 10);
        assert!(
            (settled - max_offset).abs() < 2.0,
            "scroll should settle at the end, got {} (max {max_offset})",
            settled
        );
    }

    #[test]
    fn test_scroll_does_not_snap_when_more_than_a_row_remains() {
        let temp_dir = tempdir().unwrap();
        let config_dir = tempdir().unwrap();
        create_test_files(temp_dir.path(), 40);

        let mut harness = build_harness(&temp_dir, &config_dir);
        harness.step();

        let initial = harness.state().scroll_state.expect("scroll state recorded");
        let max_offset = initial.content_height - initial.viewport_height;

        // Mid-list position: more than one row of scroll remains, so the
        // offset must stay where the user left it.
        let target = max_offset - 40.0;
        wheel_by(&mut harness, -target);
        let settled = step_until_scroll_settles(&mut harness, 15);

        assert!(
            (settled - target).abs() < 2.0,
            "mid-list scroll must not snap, got {} (expected {})",
            settled,
            target
        );
    }

    #[test]
    fn test_repeated_upward_deltas_escape_the_end_snap() {
        let temp_dir = tempdir().unwrap();
        let config_dir = tempdir().unwrap();
        create_test_files(temp_dir.path(), 40);

        let mut harness = build_harness(&temp_dir, &config_dir);
        harness.step();

        let initial = harness.state().scroll_state.expect("scroll state recorded");
        let max_offset = initial.content_height - initial.viewport_height;

        // Scroll all the way to the end first.
        wheel_by(&mut harness, -max_offset);
        let settled = step_until_scroll_settles(&mut harness, 15);
        assert!(
            (settled - max_offset).abs() < 2.0,
            "expected to reach the end, got {} (max {max_offset})",
            settled
        );

        // Now nudge upward with small deltas (like a trackpad). Each delta
        // must move toward earlier entries; without the motion gate the snap
        // would pull the offset back to the end every frame.
        let delta = 5.0;
        let nudge_steps = 5;
        for _ in 0..nudge_steps {
            wheel_by(&mut harness, delta);
            step_until_scroll_settles(&mut harness, 6);
        }

        let escaped = harness
            .state()
            .scroll_state
            .expect("scroll state recorded")
            .offset_y;
        let expected = max_offset - delta * nudge_steps as f32;
        assert!(
            escaped < max_offset - 20.0,
            "upward nudges must escape the end snap, got {} (max {max_offset})",
            escaped
        );
        assert!(
            (escaped - expected).abs() < 6.0,
            "upward nudges should accumulate, got {} (expected ~{expected})",
            escaped
        );
    }
}
