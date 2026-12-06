use crate::app::Kiorg;
use crate::ui::popup::PopupType;
use crate::ui::popup::fuzzy_search_popup::{
    FuzzyMatchResult, FuzzySearchAction, FuzzySearchItem, FuzzySearchPopupConfig, FuzzySearchState,
    fuzzy_filter,
};
use crate::visit_history::VisitHistoryEntry;
use std::borrow::Cow;
use std::cmp::Reverse;

static POPUP_CONFIG: FuzzySearchPopupConfig = FuzzySearchPopupConfig {
    title: "Teleport",
    search_hint: "Teleport to directory...",
    empty_message: "No visit history available",
    no_match_message: "No matching directories found",
    max_visible_results: Some(10),
};

/// State for the teleport popup
#[derive(Debug, Default)]
pub struct TeleportState {
    search: FuzzySearchState,
    pub cached_results: Vec<FuzzyMatchResult<VisitHistoryEntry>>,
    valid_entries: Option<Vec<VisitHistoryEntry>>,
}

impl FuzzySearchItem for VisitHistoryEntry {
    fn display_text(&self) -> Cow<'_, str> {
        self.path.to_string_lossy()
    }
}

/// Draw the teleport popup
pub fn draw(ctx: &egui::Context, app: &mut Kiorg) {
    let Some(PopupType::Teleport(state)) = &mut app.show_popup else {
        return;
    };

    let first_frame = state.valid_entries.is_none();
    let entries = state.valid_entries.get_or_insert_with(|| {
        let mut entries: Vec<_> = app
            .visit_history
            .values()
            .filter(|entry| entry.path.is_dir())
            .cloned()
            .collect();
        // The stable score sort in fuzzy_filter preserves this order for ties.
        entries.sort_by_key(|entry| Reverse((entry.count, entry.accessed_ts)));
        entries
    });
    if first_frame || state.search.update_query() {
        state.cached_results = fuzzy_filter(&state.search.query, entries);
    }

    let action = crate::ui::popup::fuzzy_search_popup::draw(
        ctx,
        &POPUP_CONFIG,
        &app.colors,
        &mut state.search,
        &state.cached_results,
    );

    match action {
        FuzzySearchAction::KeepOpen => {}
        FuzzySearchAction::Close => {
            app.show_popup = None;
        }
        FuzzySearchAction::Selected(result) => {
            app.show_popup = None;
            app.navigate_to_dir(result.path);
        }
    }
}
