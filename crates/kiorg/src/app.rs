use notify::RecursiveMode;
use notify::Watcher;
use serde::{Deserialize, Serialize};
use serde_json;
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::config::shortcuts::TraverseResult;
use crate::config::{self, LEFT_PANEL_RATIO, PREVIEW_PANEL_RATIO, colors::AppColors};
use crate::input;
use crate::models::preview_content::PreviewContent;
use crate::models::tab::{TabManager, TabManagerState};
use crate::open_wrap::{open_that, open_with, parse_desktop_exec};
use crate::ui::egui_notify::Toasts;
use crate::ui::popup::delete::DeleteConfirmResult;
use crate::ui::popup::{
    PopupType, about, action_history, add_entry, bookmark, delete, exit, file_drop,
    generic_message, open_with as open_with_popup, plugin, preview as popup_preview, sort_toggle,
    teleport, theme,
};
use crate::ui::rename::Rename;
use crate::ui::search_bar::{self, SearchBar};
use crate::ui::separator;
use crate::ui::separator::SEPARATOR_PADDING;
use crate::ui::terminal;
use crate::ui::top_banner;
use crate::ui::update;
use crate::ui::{center_panel, help_window, left_panel, notification, preview, right_panel};
use crate::visit_history::{self, VisitHistoryEntry};

/// Error type for Kiorg application
#[derive(Debug)]
pub enum KiorgError {
    /// Configuration error
    ConfigError(config::ConfigError),
    /// Directory does not exist
    DirectoryNotFound(PathBuf),
    /// Path is not a directory
    NotADirectory(PathBuf),
    /// File system watcher error
    WatcherError(String),
    /// Other error
    Other(String),
}

impl fmt::Display for KiorgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KiorgError::ConfigError(e) => write!(f, "Configuration error: {e}"),
            KiorgError::DirectoryNotFound(path) => {
                write!(f, "Directory not found: {}", path.display())
            }
            KiorgError::NotADirectory(path) => write!(f, "Not a directory: {}", path.display()),
            KiorgError::WatcherError(e) => write!(f, "File system watcher error: {e}"),
            KiorgError::Other(e) => write!(f, "{e}"),
        }
    }
}

impl Error for KiorgError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            KiorgError::ConfigError(e) => Some(e),
            _ => None,
        }
    }
}

impl From<config::ConfigError> for KiorgError {
    fn from(err: config::ConfigError) -> Self {
        KiorgError::ConfigError(err)
    }
}

/// Clipboard operation types
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clipboard {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
}

// Constants
const STATE_FILE_NAME: &str = "state.json";

// Layout constants
const PANEL_SPACING: f32 = 5.0; // Space between panels

// On macOS, notify keys watches by canonical path. Track the same identity so
// removing one symlink alias doesn't drop a watch still needed by another.
#[inline]
fn watch_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|e| {
        tracing::warn!("Failed to canonicalize watch path {}: {e}", path.display());
        path.to_path_buf()
    })
}

#[derive(Default)]
struct FsChanges {
    current: PathBuf,
    canonical: Option<PathBuf>,
    refresh_current: bool,
    refresh_parent: bool,
}

impl FsChanges {
    fn record(&mut self, event: notify::Event) {
        use notify::EventKind;
        if event.need_rescan() {
            self.refresh_current = true;
        } else if matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(_) | EventKind::Create(_)
        ) {
            let affects_current = event.paths.is_empty()
                || event.paths.iter().any(|path| {
                    let matches_dir = |dir: &Path| path == dir || path.parent() == Some(dir);
                    matches_dir(&self.current) || self.canonical.as_deref().is_some_and(matches_dir)
                });
            self.refresh_current |= affects_current;
            self.refresh_parent |= !affects_current;
        }
    }
}

/// Returns the fallback directory path to use when no valid path is available.
/// Uses the user's home directory, with a fallback to "." if that fails.
fn fallback_initial_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Serializable app state structure
#[derive(Serialize, Deserialize)]
pub struct AppState {
    pub tab_manager: TabManagerState,
    // Add more fields here in the future
}

/// Scroll area geometry captured from the previous frame, used to keep the
/// configured scrolloff context rows around the keyboard selection.
#[derive(Clone, Copy, Debug)]
pub struct ScrollSnapshot {
    pub offset_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
}

pub struct Kiorg {
    // Tab manager for file navigation
    pub tab_manager: TabManager,
    // Fields moved from AppState
    pub bookmarks: Vec<PathBuf>,
    pub config_dir_override: Option<PathBuf>,
    // Application configuration
    pub config: config::Config,
    // Merged shortcuts (defaults + user overrides) for runtime use
    pub merged_shortcuts: config::shortcuts::Shortcuts,
    // Application colors
    pub colors: AppColors,
    // Toast notifications
    pub toasts: Toasts,
    // Fields that get reset after refresh_entries
    pub selection_changed: bool, // Flag to track if selection changed
    pub ensure_selected_visible: bool,
    pub prev_path: Option<PathBuf>, // Previous path for selection preservation
    pub cached_preview_path: Option<PathBuf>,
    pub preview_content: Option<PreviewContent>,
    // fields that get reset after changing directories
    // TODO: will it crash the app if large amount of entries are deleted in the same dir?
    pub scroll_range: Option<std::ops::Range<usize>>,
    pub scroll_state: Option<ScrollSnapshot>,
    // Popup management
    pub show_popup: Option<PopupType>,
    pub clipboard: Option<Clipboard>,
    pub search_bar: SearchBar,
    pub terminal_ctx: Option<terminal::TerminalContext>,
    fs_changes: Arc<std::sync::Mutex<FsChanges>>,
    pub fs_watcher: notify::RecommendedWatcher,
    watched_paths: Vec<PathBuf>,
    // Track files that are currently being opened
    pub files_being_opened: HashMap<PathBuf, Arc<AtomicBool>>,
    // Async notification system for background operations
    pub notification_system: notification::AsyncNotification,
    // Key buffer for tracking unprocessed key presses
    pub key_buffer: Vec<crate::config::shortcuts::ShortcutKey>,
    pub shutdown_requested: bool,
    // Signal whether to scroll to display current directory in the left panel
    pub scroll_left_panel: bool,
    // Global visit history tracking
    pub visit_history: HashMap<PathBuf, VisitHistoryEntry>,
    // Async history saver for non-blocking save operations
    pub history_saver: visit_history::HistorySaver,
    // Drag and drop state - currently dragged file
    pub dragged_file: Option<PathBuf>,
    // Plugin manager for external functionality
    pub plugin_manager: crate::plugins::PluginManager,
    // Inline rename
    pub inline_rename: Option<Rename>,
    // File-chooser mode (`kiorg --picker`), see `crate::picker`
    pub picker: Option<crate::picker::PickerState>,
}

/// Resolves the application that should handle `path`: the user-configured
/// default via the XDG mime-apps spec when one resolves, falling back to the
/// first associated application.
///
/// Linux only: the XDG lookup targets the Linux default-app misclassification
/// that xdg-open suffers from. On other platforms (and in testing builds) the
/// lookup is skipped, so `open_file` keeps its previous behavior there —
/// resolved macOS results are `.app` bundle directories, which are not
/// directly executable.
///
/// Disabled in testing builds specifically: integration tests observe the open
/// flow through the `open_wrap` mocks, and CI machines have a real mime
/// database whose lookup would bypass the mocks and break the open-call
/// assertions. The real resolution logic is covered by the `mimeapps` crate's
/// own tests.
#[cfg(all(target_os = "linux", not(any(test, feature = "testing"))))]
fn resolve_mimeapps_app(path: &std::path::Path) -> Option<mimeapps::AppInfo> {
    mimeapps::get_default_app_for_file(path)
        .or_else(|| mimeapps::get_apps_for_file(path).into_iter().next())
}

#[cfg(not(all(target_os = "linux", not(any(test, feature = "testing")))))]
fn resolve_mimeapps_app(_path: &std::path::Path) -> Option<mimeapps::AppInfo> {
    None
}

impl Kiorg {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_dir: Option<PathBuf>,
        config_dir_override: Option<PathBuf>,
    ) -> Result<Self, KiorgError> {
        let config = config::load_config_with_override(config_dir_override.as_deref())?;

        // Apply user-configured font zoom before any UI is rendered
        if let Some(font) = &config.font
            && let Some(zoom) = font.zoom
        {
            cc.egui_ctx.set_zoom_factor(zoom);
        }

        // Create merged shortcuts: start with defaults and apply user overrides
        let mut merged_shortcuts = config::shortcuts::default_shortcuts();
        if let Some(user_shortcuts) = &config.shortcuts {
            // Apply user shortcuts over defaults - replace existing shortcuts for
            // these actions. Updates are deferred so that swapping the bindings of
            // two actions doesn't conflict with the not-yet-overridden defaults;
            // the tree is validated and rebuilt once, after all overrides.
            for (action, shortcuts_list) in user_shortcuts {
                merged_shortcuts.set_shortcuts_deferred(*action, shortcuts_list.clone());
            }
        }

        // Validate the merged bindings and build the shortcut tree
        if let Err(tree_error) = merged_shortcuts.rebuild_tree() {
            return Err(KiorgError::ConfigError(
                crate::config::ConfigError::ValueError(
                    tree_error,
                    std::path::PathBuf::from("__merged_shortcuts__"),
                ),
            ));
        }

        // Load colors based on theme name from config
        let colors = crate::theme::Theme::load_colors_from_config(&config);
        cc.egui_ctx.set_visuals(colors.to_visuals());

        // Determine the initial path and tab manager
        let (tab_manager, initial_path) = match initial_dir {
            // If initial directory is provided, use it
            Some(path) => {
                // For explicitly provided paths, validate and return error if invalid
                if !path.exists() {
                    return Err(KiorgError::DirectoryNotFound(path.clone()));
                }
                if !path.is_dir() {
                    return Err(KiorgError::NotADirectory(path.clone()));
                }

                let tab_manager = TabManager::new_with_config(path.clone(), Some(&config));
                (tab_manager, path)
            }
            // If no initial directory is provided, try to load from saved state
            None => {
                if let Some(tab_manager) = Self::load_app_state(config_dir_override.as_deref()) {
                    // Use the saved state's path
                    let path = tab_manager.current_tab_ref().current_path.clone();

                    // Verify that the saved path still exists
                    if !path.exists() || !path.is_dir() {
                        // If saved path doesn't exist, fall back to home directory
                        tracing::error!(
                            "Saved path in state '{}' is invalid, falling back to home directory",
                            path.display()
                        );
                        let fallback_path = fallback_initial_dir();
                        let fallback_tab_manager =
                            TabManager::new_with_config(fallback_path.clone(), Some(&config));
                        (fallback_tab_manager, fallback_path)
                    } else {
                        (tab_manager, path)
                    }
                } else {
                    // No saved state, use fallback directory
                    let path = fallback_initial_dir();
                    let tab_manager = TabManager::new_with_config(path.clone(), Some(&config));
                    (tab_manager, path)
                }
            }
        };

        let fs_changes = Arc::new(std::sync::Mutex::new(FsChanges::default()));
        let changes = Arc::clone(&fs_changes);
        let mut fs_watcher = notify::recommended_watcher(move |result| match result {
            Ok(event) => changes.lock().expect("filesystem changes").record(event),
            Err(e) => tracing::error!("File system watcher error: {e}"),
        })
        .map_err(|e| KiorgError::WatcherError(e.to_string()))?;
        let initial_watch = watch_path(&initial_path);
        fs_watcher
            .watch(&initial_watch, RecursiveMode::NonRecursive)
            .map_err(|e| KiorgError::WatcherError(e.to_string()))?;

        let bookmarks = bookmark::load_bookmarks(config_dir_override.as_deref());

        // Load visit history
        let visit_history = visit_history::load_visit_history(config_dir_override.as_deref())
            .unwrap_or_else(|e| {
                tracing::error!(err =? e, "Failed to load visit history");
                HashMap::new()
            });

        // Create async notification system
        let notification_system = notification::AsyncNotification::default();

        // Create async history saver
        let history_saver = visit_history::HistorySaver::new();

        // Initialize plugin system
        let mut plugin_manager = crate::plugins::PluginManager::new(config_dir_override.as_deref());
        match plugin_manager.load_plugins() {
            Ok(()) => {
                let loaded_plugins = plugin_manager.list_loaded();
                tracing::info!("Loaded {} plugins", loaded_plugins.len());
                tracing::debug!("Loaded plugin: {:?}", loaded_plugins.keys());
            }
            Err(e) => {
                tracing::error!("Failed to load plugins: {}", e);
            }
        }

        let mut app = Self {
            tab_manager,
            bookmarks,
            config_dir_override, // Use the provided config_dir_override
            config,              // Store the loaded config
            merged_shortcuts,    // Initialize merged_shortcuts
            colors,              // Add the colors field here
            toasts: Toasts::default().with_anchor(crate::ui::egui_notify::Anchor::BottomLeft),
            selection_changed: true,
            ensure_selected_visible: false,
            prev_path: None,
            cached_preview_path: None,
            preview_content: None,
            scroll_range: None,
            scroll_state: None,
            show_popup: None,
            clipboard: None,
            search_bar: SearchBar::new(),
            files_being_opened: HashMap::new(),
            notification_system,
            key_buffer: Vec::new(),
            terminal_ctx: None,
            shutdown_requested: false,
            fs_changes,
            scroll_left_panel: false,
            fs_watcher,
            watched_paths: vec![initial_watch],
            visit_history,
            history_saver,
            dragged_file: None,
            plugin_manager,
            inline_rename: None,
            picker: None,
        };

        crate::ui::preview::mesh::init_wgpu(cc);

        app.refresh_entries();
        Ok(app)
    }

    /// Display an error notification with a consistent timeout
    pub fn notify_error<T: ToString>(&mut self, message: T) {
        notification::notify_error(&mut self.toasts, message);
    }

    /// Display an info notification with a consistent timeout
    pub fn notify_info<T: ToString>(&mut self, message: T) {
        notification::notify_info(&mut self.toasts, message);
    }

    /// Display a success notification with a consistent timeout
    pub fn notify_success<T: ToString>(&mut self, message: T) {
        notification::notify_success(&mut self.toasts, message);
    }

    /// Check and process notification messages from background operations
    pub fn check_notifications(&mut self) {
        notification::check_notifications(self);
    }

    pub fn poll_preview_content(&mut self, ctx: &egui::Context) {
        // Handle preview content loading
        let receiver = match &self.preview_content {
            Some(PreviewContent::Loading { receiver, .. }) => receiver.clone(),
            _ => {
                return;
            }
        };
        let receiver_lock = if let Ok(receiver_lock) = receiver.lock() {
            receiver_lock
        } else {
            return;
        };
        if let Ok(result) = receiver_lock.try_recv() {
            self.preview_content = Some(match result {
                Ok(content) => content,
                Err(e) => PreviewContent::text(format!("Error loading file: {e}")),
            });
            ctx.request_repaint();
        }
    }

    /// Poll all popup viewers for async content loading
    fn poll_popup_viewers(&mut self, ctx: &egui::Context) {
        use crate::ui::popup::{PopupApp, PopupType};

        // Generic helper function to poll any viewer that implements PopupApp
        fn poll_viewer<V: PopupApp>(viewer: &mut Box<V>) -> bool {
            let result = {
                let Some(rx) = viewer.as_loading() else {
                    return false;
                };

                let Ok(rx_lock) = rx.lock() else {
                    tracing::error!("Failed to lock {} receiver", viewer.title());
                    return false;
                };

                let Ok(result) = rx_lock.try_recv() else {
                    return false;
                };

                result
            };

            **viewer = match result {
                Ok(content) => V::loaded(content),
                Err(e) => V::error(e),
            };
            true
        }

        let popup = if let Some(popup) = &mut self.show_popup {
            popup
        } else {
            return;
        };

        let did_update = match popup {
            PopupType::Pdf(pdf_viewer) => poll_viewer(pdf_viewer),
            PopupType::Ebook(ebook_viewer) => poll_viewer(ebook_viewer),
            PopupType::Image(image_viewer) => poll_viewer(image_viewer),
            PopupType::Video(video_viewer) => poll_viewer(video_viewer),
            PopupType::Plugin(plugin_viewer) => poll_viewer(plugin_viewer),
            _ => false,
        };
        if did_update {
            ctx.request_repaint();
        }
    }

    /// Get shortcuts from config or use defaults
    /// This method provides a centralized way to access shortcuts configuration
    /// that can be reused across the main input handler and popup components
    pub fn get_shortcuts(&self) -> &crate::config::shortcuts::Shortcuts {
        &self.merged_shortcuts
    }

    /// Extract shortcut action from egui input events
    /// This method provides a centralized way to process keyboard input and convert it to shortcut actions
    /// that can be reused across the main input handler and popup components
    pub fn get_shortcut_action_from_input(
        &self,
        ctx: &egui::Context,
    ) -> Option<crate::config::shortcuts::ShortcutAction> {
        let shortcuts = self.get_shortcuts();
        ctx.input(|i| {
            for event in &i.events {
                if let egui::Event::Key {
                    key,
                    modifiers,
                    pressed: true,
                    ..
                } = event
                {
                    let shortcut_key = crate::config::shortcuts::ShortcutKey {
                        key: *key,
                        modifiers: *modifiers,
                    };
                    if let TraverseResult::Action(action) = shortcuts.traverse_tree(&[shortcut_key])
                    {
                        return Some(action);
                    }
                }
            }
            None
        })
    }

    fn sync_fs_watcher(&mut self, rewatch_current: bool) {
        let current_path = &self.tab_manager.current_tab_ref().current_path;
        let current_watch = watch_path(current_path);
        {
            let mut changes = self.fs_changes.lock().expect("filesystem changes");
            changes.current.clone_from(current_path);
            changes.canonical = Some(current_watch.clone());
        }
        // Resolve the displayed parent independently: a symlink may point elsewhere.
        let mut desired = Vec::with_capacity(2);
        desired.push(current_watch.clone());
        if let Some(parent_watch) = current_path.parent().map(watch_path)
            && parent_watch != current_watch
        {
            desired.push(parent_watch);
        }

        // Unwatch paths that are no longer the active directory or its parent
        self.watched_paths.retain(|watched| {
            if desired.contains(watched) {
                // Re-register recreated destinations without tearing down a live watch.
                !rewatch_current || watched != &current_watch
            } else {
                if let Err(e) = self.fs_watcher.unwatch(watched) {
                    tracing::warn!("Failed to unwatch {}: {e}", watched.display());
                }
                false
            }
        });

        for path in desired {
            if self.watched_paths.contains(&path) {
                continue;
            }
            match self
                .fs_watcher
                .watch(path.as_path(), RecursiveMode::NonRecursive)
            {
                Ok(()) => {
                    self.watched_paths.push(path);
                }
                Err(e) => {
                    if path == current_watch {
                        self.notify_error(format!("Failed to watch directory: {e}"));
                    } else {
                        tracing::warn!("Failed to watch parent {}: {e}", path.display());
                    }
                }
            }
        }
    }

    pub fn refresh_entries(&mut self) {
        self.refresh_entries_with_watch(false);
    }

    fn refresh_entries_with_watch(&mut self, rewatch_current: bool) {
        self.sync_fs_watcher(rewatch_current);
        self.tab_manager.refresh_entries();
        // tab_manager.refresh_entries() will refresh both parent and current directory entries
        // so always refocus left panel after refresh
        self.scroll_left_panel = true;

        // Restore search filter if it was active before refresh
        if self.search_bar.query.is_some() {
            let case_insensitive = self.search_bar.case_insensitive;
            let tab = self.tab_manager.current_tab_mut();
            tab.update_filtered_cache(
                &self.search_bar.query,
                case_insensitive,
                self.search_bar.fuzzy,
            );
        }

        // --- Start: Restore Selection Preservation (Post-Sort) ---
        if let Some(prev_path) = &self.prev_path {
            self.tab_manager.select_child(prev_path);
        }
        self.selection_changed = true;
        // Clear prev_path after attempting to use it
        self.prev_path = None;

        // Always ensure selection is visible and invalidate preview cache
        self.ensure_selected_visible = true;
        self.cached_preview_path = None; // Invalidate preview cache

        if let Some(rename) = &self.inline_rename {
            let tab = self.tab_manager.current_tab_mut();
            let rename_index = tab
                .entries
                .iter()
                .position(|e| e.meta.path == rename.original_path);
            let is_visible =
                rename_index.is_some_and(|idx| tab.get_cached_filtered_entries().contains(&idx));
            if let Some(idx) = rename_index
                && is_visible
            {
                tab.update_selection(idx);
            } else {
                self.cancel_rename();
            }
        }
    }

    pub fn set_selection(&mut self, index: usize) {
        let tab = self.tab_manager.current_tab_mut();
        if tab.selected_index == index {
            return;
        }
        tab.update_selection(index);
        self.selection_changed = true;
    }

    pub fn delete_selected_entry(&mut self) {
        let tab = self.tab_manager.current_tab_mut();

        let entries_to_delete = if let Some(paths) = tab.finish_range_selection() {
            if paths.is_empty() {
                return;
            }
            paths
        } else if !tab.marked_entries.is_empty() {
            // Use marked entries for bulk deletion
            tab.marked_entries.iter().cloned().collect()
        } else if let Some(entry) = tab.selected_entry() {
            // Fall back to the currently selected entry if no entries are marked
            vec![entry.meta.path.clone()]
        } else {
            // No entries to delete
            return;
        };

        self.show_popup = Some(PopupType::Delete(
            crate::ui::popup::delete::DeleteConfirmState::Initial,
            entries_to_delete,
        ));
    }

    pub fn rename_selected_entry(&mut self) {
        let tab = self.tab_manager.current_tab_mut();
        if let Some(entry) = tab.selected_entry() {
            self.inline_rename = Some(Rename {
                original_path: entry.meta.path.clone(),
                original_name: entry.name.clone(),
                new_name: entry.name.clone(),
            });
        }
    }

    pub fn confirm_rename(&mut self) {
        let Some(rename) = self.inline_rename.as_ref() else {
            return;
        };
        let new_name = rename.new_name.trim();

        if new_name.is_empty() || new_name == rename.original_name {
            self.cancel_rename();
            return;
        }

        if let Some(message) = crate::ui::rename::invalid_filename_message(new_name) {
            self.notify_error(message);
            return;
        }

        let original_path = rename.original_path.clone();
        let new_name = new_name.to_owned();
        self.cancel_rename();

        let tab = self.tab_manager.current_tab_mut();
        if let Some(entry) = tab.entries.iter().find(|e| e.meta.path == original_path) {
            let parent = entry.meta.path.parent().unwrap_or(&tab.current_path);
            let new_path = parent.join(new_name);

            if let Err(e) = crate::utils::file_operations::omni_rename(&entry.meta.path, &new_path)
            {
                self.notify_error(format!("Failed to rename: {e}"));
            } else {
                crate::utils::preview_cache::delete_previews_for_path(&entry.meta.path);
                let old_path = entry.meta.path.clone();
                tab.action_history
                    .add_action(crate::models::action_history::ActionType::Rename {
                        operations: vec![crate::models::action_history::RenameOperation {
                            old_path,
                            new_path,
                        }],
                    });
                self.refresh_entries();
            }
        }
    }

    pub fn cancel_rename(&mut self) {
        self.inline_rename = None;
    }

    /// Common logic for copy/cut operations
    /// Returns the paths to operate on, handling range selection and marked entries
    fn prepare_clipboard_operation(&mut self) -> Vec<PathBuf> {
        let tab = self.tab_manager.current_tab_mut();

        // copy/cut exits range selection mode if active and treats the filtered range as authoritative
        if let Some(paths) = tab.finish_range_selection() {
            if paths.is_empty() {
                self.clipboard = None;
            }
            return paths;
        }

        // Check if we're operating on a single unmarked file while other files are marked
        // In such case, we should reset the marked state
        let should_clear_marked = if let Some(entry) = tab.selected_entry() {
            let selected_path = &entry.meta.path;
            // If the selected file is not marked but there are other marked files
            !tab.marked_entries.contains(selected_path) && !tab.marked_entries.is_empty()
        } else {
            false
        };

        if should_clear_marked {
            // Get the selected entry path before clearing marked entries
            let selected_path = tab.selected_entry().unwrap().meta.path.clone();
            tab.marked_entries.clear();
            vec![selected_path]
        } else {
            // Otherwise, proceed with marked entries
            if tab.marked_entries.is_empty() {
                if let Some(entry) = tab.selected_entry() {
                    vec![entry.meta.path.clone()]
                } else {
                    vec![]
                }
            } else {
                tab.marked_entries.iter().cloned().collect()
            }
        }
    }

    pub fn cut_selected_entries(&mut self) {
        let paths = self.prepare_clipboard_operation();
        if !paths.is_empty() {
            self.clipboard = Some(Clipboard::Cut(paths));
        }
    }

    pub fn copy_selected_entries(&mut self) {
        let paths = self.prepare_clipboard_operation();
        if !paths.is_empty() {
            self.clipboard = Some(Clipboard::Copy(paths));
        }
    }

    pub fn select_all_entries(&mut self) {
        let tab = self.tab_manager.current_tab_mut();
        tab.marked_entries.clear();
        let filtered_indices = tab.get_cached_filtered_entries().clone();
        for idx in filtered_indices.into_iter() {
            tab.marked_entries
                .insert(tab.entries[idx].meta.path.clone());
        }
    }

    pub fn start_drag(&mut self, file_path: PathBuf) {
        // drag & drop moves files, which is disabled in file-chooser mode
        if self.picker.is_some() {
            return;
        }
        self.dragged_file = Some(file_path);
    }

    pub fn end_drag(&mut self) -> Option<PathBuf> {
        self.dragged_file.take()
    }

    pub fn is_dragging(&self) -> bool {
        self.dragged_file.is_some()
    }

    pub fn get_dragged_file(&self) -> Option<&std::path::Path> {
        self.dragged_file.as_deref()
    }

    /// Move dragged item (file or directory) to target folder
    pub fn move_dragged_item_to_folder(&mut self, target_folder: PathBuf) {
        let dragged_item = if let Some(dragged_item) = self.end_drag() {
            dragged_item
        } else {
            return;
        };

        if dragged_item == target_folder {
            self.toasts.error("Cannot move an entry into itself");
            return;
        }

        if dragged_item.parent() == Some(&target_folder) {
            self.toasts
                .error("Entry is already in the target directory");
            return;
        }

        // Use the existing cut/move functionality
        self.clipboard = Some(Clipboard::Cut(vec![dragged_item]));
        let tab = self.tab_manager.current_tab_mut();
        if crate::ui::center_panel::handle_clipboard_operations(
            &mut self.clipboard,
            &target_folder,
            &mut tab.action_history,
            &mut self.toasts,
        ) {
            self.refresh_entries();
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let tab = self.tab_manager.current_tab_mut();
        let entries = tab.get_cached_filtered_entries(); // Get filtered entries with original indices

        if entries.is_empty() {
            return;
        }

        // Find the current position in the *filtered* list
        let current_filtered_index = entries
            .iter()
            .position(|original_index| *original_index == tab.selected_index);

        if let Some(current_idx) = current_filtered_index {
            let new_filtered_index = current_idx as isize + delta;

            // Clamp the new index to the bounds of the filtered list
            if new_filtered_index >= 0 && new_filtered_index < entries.len() as isize {
                // Get the original index from the new position in the filtered list
                let new_original_index = entries[new_filtered_index as usize];
                tab.update_selection(new_original_index);
                self.ensure_selected_visible = true;
                self.selection_changed = true;
            }
        } else {
            // If the current selection is not in the filtered list (e.g., after filter change),
            // select the first item in the filtered list.
            if let Some(&first_original_index) = entries.first() {
                tab.update_selection(first_original_index);
                self.ensure_selected_visible = true;
                self.selection_changed = true;
            }
        }
    }

    pub fn move_selection_by_page(&mut self, direction: isize) {
        let tab = self.tab_manager.current_tab_ref();
        let entries = tab.get_cached_filtered_entries();

        if entries.is_empty() {
            return;
        }

        // Calculate page size from scroll_range if available
        let page_size = if let Some(ref range) = self.scroll_range {
            // Use the visible range size as page size, with a minimum of 1
            (range.end - range.start).max(1) as isize - 1
        } else {
            // Default page size if scroll_range is not available
            10
        };

        // Find current position in filtered list
        let current_filtered_index = entries
            .iter()
            .position(|original_index| *original_index == tab.selected_index);

        if let Some(current_idx) = current_filtered_index {
            let new_filtered_index = if direction > 0 {
                // Page down: ensure we don't go past the last entry
                (current_idx as isize + page_size).min(entries.len() as isize - 1)
            } else {
                // Page up: ensure we don't go before the first entry
                (current_idx as isize - page_size).max(0)
            };
            // Only calculate movement if the new index is different from current
            if new_filtered_index != current_idx as isize {
                let movement = new_filtered_index - current_idx as isize;
                self.move_selection(movement);
            }
        } else {
            // current selected entry not in view, move and reset focus
            let movement = direction * page_size;
            self.move_selection(movement);
        }
    }

    fn navigate_to_dir_without_history(&mut self, mut path: PathBuf) {
        let tab = self.tab_manager.current_tab_mut();
        // Swap current_path with path and store the swapped path as prev_path
        std::mem::swap(&mut tab.current_path, &mut path);
        self.prev_path = Some(path);
        // Reset scroll_range to None when navigating to a new directory
        self.scroll_range = None;
        self.scroll_state = None;
        // Exit range selection mode when changing directories
        tab.range_selection_start = None;
        self.search_bar.close();
        // Reset filter when closing search bar
        tab.update_filtered_cache(&None, false, false);
        self.refresh_entries_with_watch(true);
    }

    pub fn navigate_to_dir(&mut self, path: PathBuf) {
        if !path.exists() || !path.is_dir() {
            if self.visit_history.remove(&path).is_some() {
                // Save updated visit history asynchronously
                self.history_saver
                    .save_async(&self.visit_history, self.config_dir_override.as_deref());
            }
            self.notify_error(format!(
                "Cannot navigate to '{}': Path is not a directory or doesn't exist",
                path.display()
            ));
            return;
        }
        self.navigate_to_dir_without_history(path.clone());

        // Track visit in global history
        visit_history::update_visit_history(&mut self.visit_history, &path);
        // Save visit history asynchronously (non-blocking)
        self.history_saver
            .save_async(&self.visit_history, self.config_dir_override.as_deref());

        self.tab_manager.current_tab_mut().add_to_history(path);
    }

    pub fn show_goto_path_popup(&mut self) {
        let mut path = self
            .tab_manager
            .current_tab_ref()
            .current_path
            .to_string_lossy()
            .to_string();
        if !path.ends_with(std::path::MAIN_SEPARATOR) {
            path.push(std::path::MAIN_SEPARATOR);
        }
        let mut state = crate::ui::popup::goto_path::GoToPathState::new(path);
        state.update_suggestions();
        self.show_popup = Some(crate::ui::popup::PopupType::GoToPath(state));
    }

    pub fn navigate_history_back(&mut self) {
        let tab = self.tab_manager.current_tab_mut();
        if let Some(path) = tab.history_back() {
            self.navigate_to_dir_without_history(path);
        }
    }

    pub fn navigate_history_forward(&mut self) {
        let tab = self.tab_manager.current_tab_mut();
        if let Some(path) = tab.history_forward() {
            self.navigate_to_dir_without_history(path);
        }
    }

    /// Helper function to handle common file opening logic
    fn open_file_internal<F, E>(&mut self, path: PathBuf, open_fn: F)
    where
        F: FnOnce() -> Result<(), E> + Send + 'static,
        E: std::fmt::Display + 'static,
        String: From<E>,
    {
        // Add the file to the list of files being opened
        let signal = Arc::new(AtomicBool::new(true));
        self.files_being_opened.insert(path.clone(), signal.clone());

        // Clone the notification sender for the thread
        let notification_sender = self.notification_system.get_sender();

        // Spawn a thread to open the file asynchronously
        std::thread::spawn(move || {
            match open_fn() {
                Ok(_) => {}
                Err(e) => {
                    // Send the error message back to the main thread
                    let _ = notification_sender
                        .send(notification::NotificationMessage::Error(format!("{e}")));
                }
            }
            signal.store(false, std::sync::atomic::Ordering::Relaxed);
        });
    }

    /// Open a file with the default application
    pub fn open_file(&mut self, path: PathBuf) {
        let path_clone = path.clone();
        self.open_file_internal(path, move || {
            // Prefer an application resolved via the XDG mime-apps spec with
            // shared-mime-info based detection: the fallback (xdg-open) uses
            // legacy mimetype sniffing that misclassifies some files (e.g.
            // text/markdown as text/plain) and opens the wrong application.
            let app = resolve_mimeapps_app(&path_clone);
            if let Some(app) = app {
                // Tokenize the desktop entry Exec value with quote awareness;
                // file field codes (%f, %F, %u, %U) expand to the opened file
                // at their original position.
                let Some((program, args)) = parse_desktop_exec(&app.path, &path_clone) else {
                    return Err(format!(
                        "No executable found in desktop entry: {}",
                        app.path
                    ));
                };
                let mut child = std::process::Command::new(program)
                    .args(args)
                    .spawn()
                    .map_err(|e| format!("Failed to open file with '{}': {e}", app.name))?;
                // Reap the child when it exits so it doesn't linger as a
                // zombie. If the OS refuses to create the thread, skip
                // reaping instead of panicking; the child is then reaped when
                // kiorg exits.
                let _ = std::thread::Builder::new()
                    .name("kiorg-open-reaper".to_string())
                    .spawn(move || {
                        let _ = child.wait();
                    });
                return Ok(());
            }
            open_that(&path_clone).map_err(|e| format!("Failed to open file: {e}"))
        });
    }

    /// Open a file with a custom command
    pub fn open_file_with_command(&mut self, path: PathBuf, command: String) {
        let path_clone = path.clone();
        let command_clone = command.clone();
        self.open_file_internal(path, move || {
            open_with(&path_clone, &command_clone)
                .map_err(|e| format!("Failed to open file with '{command_clone}': {e}"))
        });
    }

    pub fn process_input(&mut self, ctx: &egui::Context) {
        // Let terminal widget process all the inputs
        if self.terminal_ctx.is_some() {
            return;
        }

        // Prioritize Search Mode Input
        if search_bar::handle_key_press(ctx, self) {
            return;
        }

        // File-name field of the save dialog owns the keyboard while focused
        if crate::picker::handle_key_press(ctx, self) {
            return;
        }

        input::process_input_events(self, ctx);
    }

    pub fn calculate_panel_widths(&self, available_width: f32) -> (f32, f32, f32) {
        let total_spacing = (PANEL_SPACING * 2.0) +                    // Space between panels
                          (SEPARATOR_PADDING * 4.0) +                  // Padding around two separators
                          PANEL_SPACING +                             // Right margin
                          8.0; // Margins from both sides

        let usable_width = available_width - total_spacing;
        let left_width = usable_width * LEFT_PANEL_RATIO;
        let right_width = usable_width
            * self
                .config
                .layout
                .as_ref()
                .and_then(|l| l.preview)
                .unwrap_or(PREVIEW_PANEL_RATIO);
        let center_width = usable_width - left_width - right_width;

        (left_width, center_width, right_width)
    }

    pub fn calculate_right_panel_width(&self, ctx: &egui::Context) -> f32 {
        let screen_width = ctx.content_rect().width();
        let (_, _, right_panel_width) = self.calculate_panel_widths(screen_width);
        let pixels_per_point = ctx.pixels_per_point();
        right_panel_width * pixels_per_point
    }

    fn handle_delete_confirmation(&mut self, ctx: &egui::Context) {
        if let Some(PopupType::Delete(ref mut state, ref entries_to_delete)) = self.show_popup {
            if entries_to_delete.is_empty() {
                return;
            }

            let mut show_delete_confirm = true; // Temporary variable for compatibility

            let result = delete::handle_delete_confirmation(
                ctx,
                &mut show_delete_confirm,
                entries_to_delete,
                &self.colors,
                state,
            );

            if !show_delete_confirm {
                self.show_popup = None;
            }

            match result {
                DeleteConfirmResult::Confirm => {
                    delete::confirm_delete(self);
                }
                DeleteConfirmResult::Cancel => {
                    delete::cancel_delete(self);
                }
                DeleteConfirmResult::None => {
                    // No action taken yet
                }
            }
        }
    }

    pub fn graceful_shutdown(&mut self) {
        self.history_saver.shutdown();

        // Shutdown plugins
        if let Err(e) = self.plugin_manager.shutdown() {
            tracing::warn!("Error shutting down plugins: {}", e);
        }

        // Save application state before shutting down. A file-chooser instance must not
        // overwrite the tabs of the user's regular Kiorg session.
        if self.picker.is_none()
            && let Err(e) = self.save_app_state()
        {
            self.toasts
                .error(format!("Failed to save application state: {e}"));
        }

        #[cfg(any(test, feature = "testing"))]
        crate::utils::preview_cache::purge_cache_dir();
    }

    fn save_app_state(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_dir = config::get_kiorg_config_dir(self.config_dir_override.as_deref());

        if !config_dir.exists() {
            std::fs::create_dir_all(&config_dir)?;
        }

        // Save app state with tab_manager as a top-level key
        let state_path = config_dir.join(STATE_FILE_NAME);
        let app_state = AppState {
            tab_manager: self.tab_manager.to_state(),
            // Add more fields here in the future
        };
        let state_json = serde_json::to_string_pretty(&app_state)?;
        std::fs::write(&state_path, state_json)?;

        Ok(())
    }

    fn load_app_state(config_dir_override: Option<&std::path::Path>) -> Option<TabManager> {
        let config_dir = config::get_kiorg_config_dir(config_dir_override);
        let state_path = config_dir.join(STATE_FILE_NAME);

        if !state_path.exists() {
            return None;
        }

        match std::fs::read_to_string(&state_path) {
            Ok(json_str) => {
                // First try to parse as the new format (AppState)
                match serde_json::from_str::<AppState>(&json_str) {
                    Ok(app_state) => {
                        // Convert TabManagerState to TabManager
                        let tab_manager = TabManager::from_state(app_state.tab_manager);
                        Some(tab_manager)
                    }
                    Err(_) => {
                        // If that fails, try the old format (direct TabManagerState)
                        match serde_json::from_str::<TabManagerState>(&json_str) {
                            Ok(tab_manager_state) => {
                                // Convert TabManagerState to TabManager
                                let tab_manager = TabManager::from_state(tab_manager_state);
                                Some(tab_manager)
                            }
                            Err(e) => {
                                eprintln!("Failed to parse app state: {e}");
                                None
                            }
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("Failed to read app state file: {e}");
                None
            }
        }
    }
}

impl eframe::App for Kiorg {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        #[cfg(feature = "debug")]
        ui.set_debug_on_hover(true);

        self.poll_preview_content(ui);
        self.poll_popup_viewers(ui);
        self.check_notifications();

        let (current_changed, parent_changed) = {
            let mut changes = self.fs_changes.lock().expect("filesystem changes");
            (
                std::mem::take(&mut changes.refresh_current),
                std::mem::take(&mut changes.refresh_parent),
            )
        };
        if current_changed {
            // Store the currently selected file path in prev_path for refresh_entries to handle
            self.prev_path = {
                let tab = self.tab_manager.current_tab_ref();
                tab.selected_entry().map(|entry| entry.meta.path.clone())
            };

            self.refresh_entries();
        } else if parent_changed {
            self.tab_manager.refresh_parent_entries();
            self.scroll_left_panel = true;
        }

        // Reload the active image preview if the viewport widened beyond its downscaled texture
        let image_undersized = matches!(
            &self.preview_content,
            Some(PreviewContent::Image(img_meta))
                if img_meta.is_undersized_for_width(self.calculate_right_panel_width(ui))
        );
        if image_undersized {
            self.cached_preview_path = None;
            self.selection_changed = true;
        }

        // Update preview cache only if selection changed
        if self.selection_changed {
            preview::update_selected_cache(self, ui);
            self.selection_changed = false; // Reset flag after update
        }

        terminal::draw(ui, self);

        self.process_input(ui);

        match &mut self.show_popup {
            Some(PopupType::Help) => {
                let mut keep_open = true;
                help_window::show_help_window(
                    ui,
                    self.get_shortcuts(),
                    &mut keep_open,
                    &self.colors,
                );
                if !keep_open {
                    self.show_popup = None;
                }
            }
            Some(PopupType::About) => {
                about::show_about_popup(ui, self);
            }
            Some(PopupType::GenericMessage(_, _)) => {
                generic_message::show_generic_message_popup(ui, self);
            }
            Some(PopupType::Exit) => {
                exit::draw(ui, self);
            }
            Some(PopupType::Delete(_, _)) => {
                self.handle_delete_confirmation(ui);
            }
            Some(PopupType::DeleteProgress(_)) => {
                delete::handle_delete_progress(ui, self);
            }
            Some(PopupType::OpenWith) => {
                open_with_popup::draw(ui, self);
            }
            Some(PopupType::AddEntry(_)) => {
                add_entry::draw(ui, self);
            }
            Some(PopupType::Bookmarks(_)) => {
                // Handle bookmark popup
                let bookmark_action = bookmark::show_bookmark_popup(ui, self);
                // Process the bookmark action
                match bookmark_action {
                    bookmark::BookmarkAction::Navigate(path) => self.navigate_to_dir(path),
                    bookmark::BookmarkAction::SaveBookmarks => {
                        // Save bookmarks when the popup signals a change (e.g., deletion)
                        if let Err(e) = bookmark::save_bookmarks(
                            &self.bookmarks,
                            self.config_dir_override.as_deref(),
                        ) {
                            self.notify_error(format!("Failed to save bookmarks: {e}"));
                        }
                    }
                    bookmark::BookmarkAction::None => {}
                };
            }
            #[cfg(target_os = "windows")]
            Some(PopupType::WindowsDrives(_)) => {
                use crate::ui::popup::windows_drives;

                // Handle drives popup
                let drive_action = windows_drives::show_drives_popup(ui, self);
                // Process the drive action
                match drive_action {
                    windows_drives::DriveAction::Navigate(path) => self.navigate_to_dir(path),
                    windows_drives::DriveAction::None => {}
                };
            }
            #[cfg(target_os = "macos")]
            Some(PopupType::Volumes(_)) => {
                use crate::ui::popup::volumes;
                let volume_action = volumes::show_volumes_popup(ui, self);
                match volume_action {
                    volumes::VolumeAction::Navigate(path) => self.navigate_to_dir(path),
                    volumes::VolumeAction::None => {}
                };
            }
            Some(PopupType::Preview) => {
                popup_preview::draw(ui, self);
            }
            #[allow(clippy::collapsible_match)]
            Some(PopupType::Pdf(pdf_viewer)) => {
                if !pdf_viewer.draw(ui, &self.colors) {
                    self.show_popup = None;
                }
            }
            #[allow(clippy::collapsible_match)]
            Some(PopupType::Ebook(ebook_viewer)) => {
                if !ebook_viewer.draw(ui, &self.colors) {
                    self.show_popup = None;
                }
            }
            #[allow(clippy::collapsible_match)]
            Some(PopupType::Image(image_viewer)) => {
                if !image_viewer.draw(ui, &self.colors) {
                    self.show_popup = None;
                }
            }
            #[allow(clippy::collapsible_match)]
            Some(PopupType::Video(video_viewer)) => {
                if !video_viewer.draw(ui, &self.colors) {
                    self.show_popup = None;
                }
            }
            #[allow(clippy::collapsible_match)]
            Some(PopupType::Plugin(plugin_viewer)) => {
                if !plugin_viewer.draw(ui, &self.colors) {
                    self.show_popup = None;
                }
            }
            Some(PopupType::Themes(_)) => {
                theme::draw(self, ui);
            }
            Some(PopupType::Plugins) => {
                plugin::draw(self, ui);
            }
            Some(PopupType::FileDrop(_)) => {
                file_drop::draw(ui, self);
            }
            Some(PopupType::Teleport(_)) => {
                teleport::draw(ui, self);
            }
            Some(PopupType::SortToggle) => {
                sort_toggle::show_sort_toggle_popup(self, ui);
            }
            Some(PopupType::UpdateConfirm(_)) => {
                update::show_update_confirm_popup(ui, self);
            }
            Some(PopupType::UpdateProgress(_)) => {
                update::show_update_progress(ui, self);
            }
            Some(PopupType::UpdateRestart) => {
                update::show_update_restart_popup(ui, self);
            }
            Some(PopupType::ActionHistory) => {
                action_history::draw(ui, self);
            }
            Some(PopupType::GoToPath(_)) => {
                crate::ui::popup::goto_path::draw(ui, self);
            }
            None => {}
        }

        let available_rect = ui.available_rect_before_wrap();
        let layout = *ui.layout();

        // WORKAROUND: We use `.global_scope(true)` to shield the main file manager UI from ID shifts.
        // Dynamic elements drawn above (like `terminal::draw`'s bottom panel) consume auto-IDs from the root `ui`,
        // which advances `ui`'s internal counter. If we drew `CentralPanel` directly on the root `ui`,
        // its ID would be hashed with that advanced counter, causing the IDs of every single row
        // in the file manager to completely change whenever the terminal opens or closes.
        // `.global_scope(true)` creates a child UI with an absolute, completely fresh ID namespace
        // that completely ignores the parent's auto-ID counter, ensuring perfect ID stability.
        let mut stable_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(available_rect)
                .layout(layout)
                .id_salt("stable_main_layout")
                .global_scope(true),
        );

        egui::CentralPanel::default().show_inside(&mut stable_ui, |ui| {
            let total_available_height = ui.available_height();

            // Draw top banner and measure its height
            let top_banner_response = ui.scope(|ui| {
                top_banner::draw(self, ui);
            });
            let top_banner_height = top_banner_response.response.rect.height();

            // Calculate panel widths
            let (left_width, center_width, right_width) =
                self.calculate_panel_widths(ui.available_width());

            // Main panels layout
            ui.horizontal(|ui| {
                let container_height =
                    crate::ui::clamp_height(total_available_height - top_banner_height);
                ui.spacing_mut().item_spacing.x = PANEL_SPACING;
                ui.set_min_height(container_height);

                let content_height = crate::ui::clamp_height(
                    container_height - ui.spacing().item_spacing.x * 2.0 - PANEL_SPACING,
                );

                if let Some(path) = left_panel::draw(self, ui, left_width, content_height) {
                    self.navigate_to_dir(path);
                }
                separator::draw_vertical_separator(ui);

                center_panel::draw(self, ui, center_width, content_height);
                separator::draw_vertical_separator(ui);

                let ctx = ui.ctx().clone();
                right_panel::draw(self, &ctx, ui, right_width, content_height);
                ui.add_space(PANEL_SPACING);
            });
        });

        search_bar::draw(ui, self);
        crate::picker::draw(ui, self);

        if self.shutdown_requested {
            self.graceful_shutdown();
            ui.send_viewport_cmd(egui::ViewportCommand::Close);
            self.shutdown_requested = false;
        }

        // Draw toast notifications
        self.toasts.show(ui);
    }
}
