use crate::app::Kiorg;
use crate::ui::popup::PopupType;
use crate::ui::popup::fuzzy_search_popup::{
    FuzzyMatchResult, FuzzySearchAction, FuzzySearchItem, FuzzySearchPopupConfig, FuzzySearchState,
};
use crate::visit_history::VisitHistoryEntry;
use nucleo::{Config as NucleoConfig, Matcher, Utf32Str};
use std::borrow::Cow;

static POPUP_CONFIG: FuzzySearchPopupConfig = FuzzySearchPopupConfig {
    title: "Teleport",
    search_hint: "Teleport to directory...",
    empty_message: "No visit history available",
    no_match_message: "No matching directories found",
    max_visible_results: Some(10),
};

/// State for the teleport popup
#[derive(Debug, Clone)]
pub struct TeleportState {
    pub query: String,
    pub selected_index: usize,
    pub focus_input: bool,
    last_query: Option<String>,
    cached_results: Vec<FuzzyMatchResult<TeleportSearchResult>>,
    valid_entries: Option<Vec<VisitHistoryEntry>>,
}

impl PartialEq for TeleportState {
    fn eq(&self, other: &Self) -> bool {
        self.query == other.query
            && self.selected_index == other.selected_index
            && self.focus_input == other.focus_input
    }
}

impl Eq for TeleportState {}

impl TeleportState {
    pub fn cached_results(&self) -> &[FuzzyMatchResult<TeleportSearchResult>] {
        &self.cached_results
    }
}

impl Default for TeleportState {
    fn default() -> Self {
        Self {
            query: String::new(),
            selected_index: 0,
            focus_input: true,
            last_query: None,
            cached_results: Vec::new(),
            valid_entries: None,
        }
    }
}

/// Represents a search result with visit history data
#[derive(Debug, Clone)]
pub struct TeleportSearchResult {
    pub entry: VisitHistoryEntry,
}

impl FuzzySearchItem for TeleportSearchResult {
    fn display_text(&self) -> Cow<'_, str> {
        self.entry.path.to_string_lossy()
    }

    fn secondary_text(&self) -> Option<Cow<'_, str>> {
        None
    }

    fn search_text(&self) -> Cow<'_, str> {
        self.entry.path.to_string_lossy()
    }
}

fn get_search_results_from_valid(
    query: &str,
    valid_entries: &[VisitHistoryEntry],
) -> Vec<FuzzyMatchResult<TeleportSearchResult>> {
    // If query is empty, just return all directories sorted by access count
    if query.is_empty() {
        let mut results: Vec<FuzzyMatchResult<TeleportSearchResult>> = valid_entries
            .iter()
            .map(|entry| FuzzyMatchResult {
                item: TeleportSearchResult {
                    entry: entry.clone(),
                },
                score: 0, // Score not relevant for empty query
            })
            .collect();

        // Sort by access count (descending), then by recent access (descending)
        results.sort_by(|a, b| {
            b.item
                .entry
                .count
                .cmp(&a.item.entry.count)
                .then_with(|| b.item.entry.accessed_ts.cmp(&a.item.entry.accessed_ts))
        });

        return results;
    }

    // For non-empty queries, use fuzzy matching
    let mut config = NucleoConfig::DEFAULT;
    config.ignore_case = true;
    let mut matcher = Matcher::new(config);

    // Create needle UTF32 once outside the loop for efficiency
    let mut needle_buf = Vec::new();
    let needle = query.to_lowercase();
    let needle_utf32 = Utf32Str::new(&needle, &mut needle_buf);
    let mut haystack_buf = Vec::new();

    let mut results: Vec<FuzzyMatchResult<TeleportSearchResult>> = valid_entries
        .iter()
        .filter_map(|entry| {
            let path_str = entry.path.to_string_lossy();
            haystack_buf.clear();
            let haystack_utf32 = Utf32Str::new(&path_str, &mut haystack_buf);

            matcher
                .fuzzy_match(haystack_utf32, needle_utf32)
                .map(|score| FuzzyMatchResult {
                    item: TeleportSearchResult {
                        entry: entry.clone(),
                    },
                    score,
                })
        })
        .collect();

    // Sort by score (descending), then by access count (descending), then by recent access (descending)
    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.item.entry.count.cmp(&a.item.entry.count))
            .then_with(|| b.item.entry.accessed_ts.cmp(&a.item.entry.accessed_ts))
    });

    results
}

/// Draw the teleport popup
pub fn draw(ctx: &egui::Context, app: &mut Kiorg) {
    let mut state = if let Some(PopupType::Teleport(state)) = app.show_popup.take() {
        state
    } else {
        return;
    };

    // Validate directory existence once when the popup opens instead of on every frame
    let valid_entries = state.valid_entries.get_or_insert_with(|| {
        app.visit_history
            .iter()
            .filter(|(path, _)| path.is_dir())
            .map(|(_, entry)| entry.clone())
            .collect()
    });

    if state.last_query.as_deref() != Some(state.query.as_str()) {
        state.cached_results = get_search_results_from_valid(&state.query, valid_entries);
        state.last_query = Some(state.query.clone());
    }

    let mut fuzzy_state = FuzzySearchState::new(state.query.clone());
    fuzzy_state.selected_index = state.selected_index;

    let action = crate::ui::popup::fuzzy_search_popup::draw(
        ctx,
        &POPUP_CONFIG,
        &app.colors,
        &mut fuzzy_state,
        &state.cached_results,
    );

    match action {
        FuzzySearchAction::KeepOpen => {
            state.query = fuzzy_state.query;
            state.selected_index = fuzzy_state.selected_index;
            state.focus_input = false;
            app.show_popup = Some(PopupType::Teleport(state));
        }
        FuzzySearchAction::Close => {
            app.show_popup = None;
        }
        FuzzySearchAction::Selected(result) => {
            app.show_popup = None;
            app.navigate_to_dir(result.entry.path);
        }
    }
}
