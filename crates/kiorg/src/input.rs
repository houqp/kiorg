use crate::config::shortcuts::ShortcutKey;
use crate::config::shortcuts::{ShortcutAction, TraverseResult};
use crate::ui::center_panel;
use crate::ui::popup::{add_entry, bookmark, file_drop, preview as popup_preview, sort_toggle};
use crate::ui::terminal;
use egui::{Key, Modifiers};

use super::app::Kiorg;
use super::ui::popup::PopupType;

#[inline]
fn is_cancel_keys(key: Key) -> bool {
    key == Key::Escape || key == Key::Q
}

// Helper function to handle a shortcut action
#[allow(clippy::too_many_lines)]
fn handle_shortcut_action(app: &mut Kiorg, ctx: &egui::Context, action: &ShortcutAction) {
    if app.picker.is_some() {
        use crate::picker::{self, Disposition};
        match picker::intercept(action) {
            Disposition::Activate => {
                picker::activate(app, None);
                return;
            }
            Disposition::Cancel => {
                picker::cancel(app);
                return;
            }
            Disposition::Block => {
                app.notify_info("Not available in file chooser mode");
                return;
            }
            Disposition::Pass => {}
        }
    }

    match action {
        ShortcutAction::ShowFilePreview => popup_preview::handle_show_file_popup(app, ctx),
        ShortcutAction::MoveDown => app.move_selection(1),
        ShortcutAction::MoveUp => app.move_selection(-1),
        ShortcutAction::GoToParentDirectory => {
            let parent_path = app
                .tab_manager
                .current_tab_ref()
                .current_path
                .parent()
                .map(std::path::Path::to_path_buf);
            if let Some(parent) = parent_path {
                app.navigate_to_dir(parent);
            }
        }
        ShortcutAction::OpenDirectory => {
            let tab = app.tab_manager.current_tab_ref();
            if let Some(selected_entry) = tab.entries.get(tab.selected_index) {
                let path = selected_entry.meta.path.clone();
                if path.is_dir() {
                    app.navigate_to_dir(path);
                }
            }
        }
        ShortcutAction::OpenDirectoryOrFile => {
            let tab = app.tab_manager.current_tab_ref();
            if let Some(selected_entry) = tab.entries.get(tab.selected_index) {
                let path = selected_entry.meta.path.clone();
                if path.is_dir() {
                    app.navigate_to_dir(path);
                } else if path.is_file() {
                    // TODO: write a test for this
                    // only open file on enter
                    app.open_file(path);
                }
            }
        }
        ShortcutAction::GoToFirstEntry => {
            let tab = app.tab_manager.current_tab_mut();
            if !tab.entries.is_empty()
                && let Some(&index) = tab.get_cached_filtered_entries().first()
            {
                tab.update_selection(index);
                app.ensure_selected_visible = true;
                app.selection_changed = true;
            }
        }
        ShortcutAction::GoToLastEntry => {
            let tab = app.tab_manager.current_tab_mut();
            if !tab.entries.is_empty()
                && let Some(&index) = tab.get_cached_filtered_entries().last()
            {
                tab.update_selection(index);
                app.ensure_selected_visible = true;
                app.selection_changed = true;
            }
        }
        ShortcutAction::DeleteEntry => app.delete_selected_entry(),
        ShortcutAction::RenameEntry => app.rename_selected_entry(),
        ShortcutAction::AddEntry => app.show_popup = Some(PopupType::AddEntry(String::new())),
        ShortcutAction::SelectEntry => {
            let tab = app.tab_manager.current_tab_mut();

            if tab.is_range_selection_active() {
                return;
            }

            if let Some(entry) = tab.entries.get(tab.selected_index) {
                let path = &entry.meta.path;
                if tab.marked_entries.contains(path) {
                    // Unmark the entry
                    tab.marked_entries.remove(path);

                    // If this entry is in the clipboard as a cut or copy operation, remove it
                    match &mut app.clipboard {
                        Some(
                            crate::app::Clipboard::Cut(paths) | crate::app::Clipboard::Copy(paths),
                        ) => {
                            // Remove the path from the clipboard's paths list
                            paths.retain(|p| p != path);

                            // If the clipboard's paths list becomes empty, set the clipboard to None
                            if paths.is_empty() {
                                app.clipboard = None;
                            }
                        }
                        None => {}
                    }
                } else {
                    // Mark the entry
                    tab.marked_entries.insert(path.clone());
                }
            }
        }
        ShortcutAction::CopyEntry => app.copy_selected_entries(),
        ShortcutAction::CutEntry => app.cut_selected_entries(),
        ShortcutAction::PasteEntry => {
            let tab = app.tab_manager.current_tab_mut();
            // Clear marked entries after paste operation
            tab.marked_entries.clear();
            if center_panel::handle_clipboard_operations(
                &mut app.clipboard,
                &tab.current_path,
                &mut tab.action_history,
                &mut app.toasts,
            ) {
                app.refresh_entries();
            }
        }
        ShortcutAction::CreateTab => {
            let current_path = app.tab_manager.current_tab_ref().current_path.clone();
            app.tab_manager.add_tab(current_path);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab1 => {
            app.tab_manager.switch_to_tab(0);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab2 => {
            app.tab_manager.switch_to_tab(1);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab3 => {
            app.tab_manager.switch_to_tab(2);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab4 => {
            app.tab_manager.switch_to_tab(3);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab5 => {
            app.tab_manager.switch_to_tab(4);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab6 => {
            app.tab_manager.switch_to_tab(5);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab7 => {
            app.tab_manager.switch_to_tab(6);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab8 => {
            app.tab_manager.switch_to_tab(7);
            app.refresh_entries();
        }
        ShortcutAction::SwitchToTab9 => {
            app.tab_manager.switch_to_tab(8);
            app.refresh_entries();
        }
        ShortcutAction::CloseCurrentTab => {
            if app.tab_manager.close_current_tab() {
                // Refresh entries in case the active tab changed
                app.refresh_entries();
            }
        }
        ShortcutAction::ToggleBookmark => bookmark::toggle_bookmark(app),
        ShortcutAction::ShowBookmarks => app.show_popup = Some(PopupType::Bookmarks(0)),
        #[cfg(target_os = "windows")]
        ShortcutAction::ShowWindowsDrives => app.show_popup = Some(PopupType::WindowsDrives(0)),
        #[cfg(target_os = "macos")]
        ShortcutAction::ShowVolumes => app.show_popup = Some(PopupType::Volumes(0)),
        ShortcutAction::OpenTerminal => {
            let path = app.tab_manager.current_tab_mut().current_path.clone();
            match terminal::TerminalContext::new(ctx, path) {
                Ok(terminal_ctx) => {
                    app.terminal_ctx = Some(terminal_ctx);
                }
                Err(error) => {
                    tracing::error!(err = ?error, "error creating terminal");
                    app.notify_error(error);
                }
            }
        }
        ShortcutAction::ShowHelp => {
            // Toggle help popup
            if matches!(app.show_popup, Some(PopupType::Help)) {
                app.show_popup = None;
            } else {
                app.show_popup = Some(PopupType::Help);
            }
        }
        ShortcutAction::Exit => app.show_popup = Some(PopupType::Exit),
        ShortcutAction::ActivateSearch => app.search_bar.activate(),
        ShortcutAction::ShowTeleport => {
            app.show_popup = Some(PopupType::Teleport(
                crate::ui::popup::teleport::TeleportState::default(),
            ));
        }
        ShortcutAction::GoToPath => {
            app.show_goto_path_popup();
        }
        ShortcutAction::ShowSortToggle => {
            app.show_popup = Some(PopupType::SortToggle);
        }
        ShortcutAction::ShowActionHistory => {
            app.show_popup = Some(PopupType::ActionHistory);
        }
        ShortcutAction::Undo => {
            crate::ui::popup::action_history::undo_last_action(app);
        }
        ShortcutAction::Redo => {
            crate::ui::popup::action_history::redo_last_action(app);
        }
        ShortcutAction::GoBackInHistory => app.navigate_history_back(),
        ShortcutAction::GoForwardInHistory => app.navigate_history_forward(),
        ShortcutAction::SwitchToNextTab => {
            let current_index = app.tab_manager.get_current_tab_index();
            let total_tabs = app.tab_manager.get_tab_count();
            if total_tabs > 1 {
                let next_index = (current_index + 1) % total_tabs;
                app.tab_manager.switch_to_tab(next_index);
                app.refresh_entries();
            }
        }
        ShortcutAction::SwitchToPreviousTab => {
            let current_index = app.tab_manager.get_current_tab_index();
            let total_tabs = app.tab_manager.get_tab_count();
            if total_tabs > 1 {
                let prev_index = (current_index + total_tabs - 1) % total_tabs;
                app.tab_manager.switch_to_tab(prev_index);
                app.refresh_entries();
            }
        }
        ShortcutAction::OpenWithCommand => {
            let tab = app.tab_manager.current_tab_ref();
            if let Some(_selected_entry) = tab.selected_entry() {
                // Show the open with popup with an empty command string
                // Now works for both files and directories
                app.show_popup = Some(PopupType::OpenWith);
            }
        }
        ShortcutAction::PageUp => app.move_selection_by_page(-1),
        ShortcutAction::PageDown => app.move_selection_by_page(1),
        ShortcutAction::SelectAllEntries => app.select_all_entries(),
        ShortcutAction::ToggleRangeSelection => {
            let tab = app.tab_manager.current_tab_mut();
            let was_active = tab.is_range_selection_active();
            tab.toggle_range_selection();

            // If we just entered range selection mode, clear clipboard
            if !was_active && tab.is_range_selection_active() {
                app.clipboard = None;
            }
        }
        ShortcutAction::ToggleHiddenFiles => {
            app.tab_manager.toggle_show_hidden();
            app.refresh_entries();
        }
        ShortcutAction::CopyPath => {
            let tab = app.tab_manager.current_tab_ref();
            if let Some(selected_entry) = tab.entries.get(tab.selected_index) {
                let path_str = selected_entry.meta.path.to_string_lossy().to_string();
                ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(path_str)));
                app.toasts.info("Path copied to system clipboard");
            }
        }
        ShortcutAction::CopyName => {
            let tab = app.tab_manager.current_tab_ref();
            if let Some(selected_entry) = tab.entries.get(tab.selected_index) {
                let name = selected_entry.name.clone();
                ctx.output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(name)));
                app.toasts.info("Name copied to system clipboard");
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
fn process_key(
    app: &mut Kiorg,
    ctx: &egui::Context,
    key: Key,
    modifiers: Modifiers,
    pressed: bool,
) {
    if !pressed {
        return;
    }

    // TextEdit handles all keys during inline rename
    if app.inline_rename.is_some() {
        return;
    }

    // Handle special modal states first based on the show_popup field
    match &app.show_popup {
        #[allow(clippy::collapsible_match)]
        Some(PopupType::Preview) | Some(PopupType::Pdf(_)) | Some(PopupType::Ebook(_)) => {
            if is_cancel_keys(key) {
                popup_preview::close_popup(app);
                return;
            }
            // Special handling for PDF navigation follows below
        }
        Some(PopupType::Image(_)) | Some(PopupType::Plugin(_)) | Some(PopupType::Video(_)) => {
            if is_cancel_keys(key) {
                popup_preview::close_popup(app);
            }
            return;
        }
        Some(PopupType::Exit) => {
            if key == Key::Enter {
                crate::ui::popup::exit::confirm_exit(app);
            } else if is_cancel_keys(key) {
                crate::ui::popup::exit::cancel_exit(app);
            }
            return;
        }
        Some(PopupType::Delete(_, _)) => {
            if key == Key::Enter {
                crate::ui::popup::delete::confirm_delete(app);
            } else if is_cancel_keys(key) {
                crate::ui::popup::delete::cancel_delete(app);
            }
            return;
        }
        Some(PopupType::OpenWith) => {
            if key == Key::Enter {
                crate::ui::popup::open_with::handle_confirm(app, ctx);
            } else if is_cancel_keys(key) {
                crate::ui::popup::open_with::handle_cancel(app, ctx);
            }
            return;
        }
        Some(PopupType::Help) => {
            if is_cancel_keys(key) || key == Key::Enter || key == Key::Questionmark {
                app.show_popup = None;
            }
            return;
        }
        Some(PopupType::About) => {
            if is_cancel_keys(key) {
                app.show_popup = None;
            }
            return;
        }
        Some(PopupType::GenericMessage(_, _)) => {
            if is_cancel_keys(key) {
                app.show_popup = None;
            }
            return;
        }
        #[allow(clippy::collapsible_match)]
        Some(PopupType::AddEntry(_)) => {
            if add_entry::handle_key_press(ctx, app) {
                return;
            }
        }
        #[allow(clippy::collapsible_match)]
        Some(PopupType::FileDrop(files)) => {
            if file_drop::handle_key_press(ctx, app, files.clone()) {
                return;
            }
        }
        Some(PopupType::Themes(_) | PopupType::Bookmarks(_) | PopupType::Plugins) => {
            // Theme popup input is handled in the popup itself
            // Bookmark popup input is handled in show_bookmark_popup
            // Plugins popup input is handled in the popup itself
            return;
        }
        #[cfg(target_os = "windows")]
        Some(PopupType::WindowsDrives(_)) => {
            // Drives popup input is handled in show_drives_popup
            return;
        }
        #[cfg(target_os = "macos")]
        Some(PopupType::Volumes(_)) => {
            // Volumes popup input is handled in show_volumes_popup
            return;
        }
        Some(PopupType::DeleteProgress(_)) => {
            // Delete progress popup doesn't handle input - just return
            return;
        }
        Some(PopupType::Teleport(_)) => {
            // Teleport popup handles its own input - just return
            return;
        }
        Some(PopupType::GoToPath(_)) => {
            // GoToPath popup handles its own input - just return
            return;
        }
        Some(PopupType::SortToggle) => {
            if is_cancel_keys(key) {
                app.show_popup = None;
            } else {
                sort_toggle::handle_sort_toggle_key(app, key);
            }
            return;
        }
        Some(PopupType::ActionHistory) => {
            // Action history popup handles its own input (scrolling, clicking)
            // Just allow escape to close
            if is_cancel_keys(key) {
                app.show_popup = None;
            }
            return;
        }
        Some(
            PopupType::UpdateConfirm(_) | PopupType::UpdateProgress(_) | PopupType::UpdateRestart,
        ) => {
            // These popups handle their own input or don't handle any - just return
            return;
        }
        None => {}
    }

    // Special handling for PDF navigation which needs mutable access to metadata
    if let Some(PopupType::Pdf(pdf_viewer)) = &mut app.show_popup {
        use crate::ui::popup::pdf_viewer;
        if let pdf_viewer::PdfViewer::Loaded(pdf_meta) = pdf_viewer.as_mut() {
            pdf_viewer::handle_preview_popup_input_pdf(pdf_meta, key, modifiers, ctx);
        }
        return;
    }

    // Handle ESC key to clear search filter when search is active but not focused
    if key == Key::Escape && app.search_bar.query.is_some() && !app.search_bar.focus {
        app.search_bar.close();
        // Reset filter when closing search bar
        let tab = app.tab_manager.current_tab_mut();
        tab.update_filtered_cache(&None, false, false);
        return;
    }

    // File-chooser mode: Esc / Ctrl+Enter / Tab
    if app.picker.is_some() && crate::picker::handle_raw_key(app, key, modifiers) {
        return;
    }

    // Add current key with modifiers to buffer for sequence matching
    app.key_buffer.push(ShortcutKey { key, modifiers });

    match app.get_shortcuts().traverse_tree(&app.key_buffer) {
        TraverseResult::Action(action) => {
            app.key_buffer.clear();
            handle_shortcut_action(app, ctx, &action);
        }
        TraverseResult::Partial => {
            // Keep buffer as is, wait for more keys
        }
        TraverseResult::NoMatch => {
            // No match found, clear the buffer
            app.key_buffer.clear();
        }
    }
}

pub(crate) fn process_input_events(app: &mut Kiorg, ctx: &egui::Context) {
    let events = ctx.input(|i| i.events.clone());
    for event in events {
        if let egui::Event::Key {
            key,
            modifiers,
            pressed,
            ..
        } = event
        {
            process_key(app, ctx, key, modifiers, pressed);
        }
    }
}
