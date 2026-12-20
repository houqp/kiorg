/// Reference:
///  https://specifications.freedesktop.org/mime-apps/latest/index.html
///  https://wiki.archlinux.org/title/XDG_MIME_Applications
use super::AppInfo;
use file_type::FileType;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Parse a mimeapps.list file and return Default/Added/Removed associations
/// for `mimetype`, keyed by section. Defaults are kept separate from added
/// associations: per the XDG mime-apps spec only `[Default Applications]`
/// decides the default handler, while added associations and MIME-discovered
/// handlers are merely candidates.
fn parse_mimeapps_file(path: &Path, mimetype: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let Ok(content) = fs::read_to_string(path) else {
        return (Vec::new(), Vec::new(), Vec::new());
    };

    let mut defaults = Vec::new();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut current_section = None;

    for line in content.lines() {
        let line = line.trim();

        // Skip comments
        if line.starts_with('#') {
            continue;
        }

        // Handle section headers
        if line.starts_with('[') && line.ends_with(']') {
            current_section = match line {
                "[Default Applications]" => Some("default"),
                "[Added Associations]" => Some("added"),
                "[Removed Associations]" => Some("removed"),
                _ => None,
            };
            continue;
        }

        // Parse associations in current section
        let Some(section) = current_section else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != mimetype {
            continue;
        }

        let apps: Vec<String> = value
            .split(';')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();

        match section {
            "default" => defaults.extend(apps),
            "added" => added.extend(apps),
            "removed" => removed.extend(apps),
            _ => {}
        }
    }

    (defaults, added, removed)
}

/// Get XDG directories from environment or use defaults
fn get_xdg_config_home() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .map(|h| h.join(".config"))
                .unwrap_or_else(|| PathBuf::from(".config"))
        })
}

fn get_xdg_config_dirs() -> Vec<PathBuf> {
    std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .map(|dirs| {
            dirs.split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")])
}

fn get_xdg_data_home() -> PathBuf {
    std::env::var("XDG_DATA_HOME")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .map(|h| h.join(".local/share"))
                .unwrap_or_else(|| PathBuf::from(".local/share"))
        })
}

fn get_xdg_data_dirs() -> Vec<PathBuf> {
    std::env::var("XDG_DATA_DIRS")
        .ok()
        .map(|dirs| {
            dirs.split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        })
}

/// Get the current desktop(s) from XDG_CURRENT_DESKTOP
fn get_current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .ok()
        .map(|desktop| {
            desktop
                .split(':')
                .map(|d| d.trim().to_lowercase())
                .filter(|d| !d.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Build list of mimeapps.list paths to check in order
fn get_mimeapps_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let desktops = get_current_desktops();

    let config_home = get_xdg_config_home();
    let config_dirs = get_xdg_config_dirs();
    let data_home = get_xdg_data_home();
    let data_dirs = get_xdg_data_dirs();

    // Desktop-specific config home
    for desktop in &desktops {
        paths.push(config_home.join(format!("{}-mimeapps.list", desktop)));
    }

    // Config home
    paths.push(config_home.join("mimeapps.list"));

    // Desktop-specific config dirs
    for desktop in &desktops {
        for dir in &config_dirs {
            paths.push(dir.join(format!("{}-mimeapps.list", desktop)));
        }
    }

    // Config dirs
    for dir in &config_dirs {
        paths.push(dir.join("mimeapps.list"));
    }

    // Desktop-specific data home (deprecated)
    for desktop in &desktops {
        paths.push(
            data_home
                .join("applications")
                .join(format!("{}-mimeapps.list", desktop)),
        );
    }

    // Data home (deprecated)
    paths.push(data_home.join("applications/mimeapps.list"));

    // Desktop-specific data dirs
    for desktop in &desktops {
        for dir in &data_dirs {
            paths.push(
                dir.join("applications")
                    .join(format!("{}-mimeapps.list", desktop)),
            );
        }
    }

    // Data dirs
    for dir in &data_dirs {
        paths.push(dir.join("applications/mimeapps.list"));
    }

    paths
}

/// Check if a desktop file lists the given mimetype
fn desktop_file_has_mimetype(path: &Path, mimetype: &str) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };

    content
        .lines()
        .find(|line| line.starts_with("MimeType="))
        .map(|line| line[9..].split(';').any(|m| m == mimetype))
        .unwrap_or(false)
}

/// Find a desktop file by name in XDG data directories
/// Handles vendor-prefixed names (e.g., vendor-app.desktop -> vendor/app.desktop)
fn find_desktop_file(desktop_name: &str) -> Option<PathBuf> {
    let data_home = get_xdg_data_home();
    let data_dirs = get_xdg_data_dirs();

    for data_dir in std::iter::once(data_home).chain(data_dirs) {
        let apps_dir = data_dir.join("applications");

        // Try direct path first
        let direct_path = apps_dir.join(desktop_name);
        if direct_path.exists() {
            return Some(direct_path);
        }

        // Try vendor-prefixed path (e.g., foo-bar.desktop -> foo/bar.desktop)
        if let Some((vendor, app)) = desktop_name.split_once('-') {
            let vendor_path = apps_dir.join(vendor).join(app);
            if vendor_path.exists() {
                return Some(vendor_path);
            }
        }

        // Search in subdirectories
        if let Ok(entries) = fs::read_dir(&apps_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    let subdir_path = path.join(desktop_name);
                    if subdir_path.exists() {
                        return Some(subdir_path);
                    }
                }
            }
        }
    }

    None
}

/// Parse a desktop file to extract Name and Exec fields
fn parse_desktop_file(path: &Path) -> Option<AppInfo> {
    let content = fs::read_to_string(path).ok()?;
    let mut name = None;
    let mut exec = None;
    let mut in_desktop_entry = false;

    for line in content.lines() {
        let line = line.trim();

        // Skip comments
        if line.starts_with('#') {
            continue;
        }

        // Track if we're in [Desktop Entry] section
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }

        if !in_desktop_entry {
            continue;
        }

        // `Hidden=true` marks the entry as deleted for this user: never
        // launch it, and let candidate resolution fall through to the next
        // handler. (`NoDisplay=true` only hides it from menus, so it stays
        // launchable.)
        if line.strip_prefix("Hidden=") == Some("true") {
            return None;
        }

        if line.starts_with("Name=") && name.is_none() {
            name = Some(line[5..].to_string());
        }
        if let Some(stripped) = line.strip_prefix("Exec=") {
            exec = Some(stripped.to_string());
        }
    }

    match (name, exec) {
        (Some(n), Some(e)) => Some(AppInfo {
            path: e, // Keep full exec command for launching
            name: n,
        }),
        _ => None,
    }
}

/// Process desktop files in a directory and add matching apps to results
fn process_desktop_files(
    dir: &Path,
    mimetype: &str,
    blacklist: &HashSet<String>,
    seen: &mut HashSet<String>,
    results: &mut Vec<AppInfo>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().is_some_and(|ext| ext == "desktop") {
            continue;
        }

        let Some(filename) = path.file_name() else {
            continue;
        };
        let filename_str = filename.to_string_lossy();

        if blacklist.contains(filename_str.as_ref()) {
            continue;
        }
        if !desktop_file_has_mimetype(&path, mimetype) {
            continue;
        }
        // Deduplicate by desktop id against entries already resolved from
        // mimeapps.list associations (and against other scanned files).
        // This runs after the mimetype check so that a scanned entry that
        // does not declare the type never suppresses an explicit
        // association for the same desktop id found in a later file.
        if !seen.insert(filename_str.to_string()) {
            continue;
        }

        if let Some(app_info) = parse_desktop_file(&path) {
            results.push(app_info);
        }
    }
}

/// Process added associations by finding and parsing their desktop files
fn process_added_associations(
    desktop_names: Vec<String>,
    blacklist: &HashSet<String>,
    seen: &mut HashSet<String>,
    results: &mut Vec<AppInfo>,
) {
    for desktop_name in desktop_names {
        if blacklist.contains(&desktop_name) {
            continue;
        }
        // Deduplicate by desktop id so an app referenced by several
        // mimeapps.list files, or also found by a directory scan below,
        // yields a single entry.
        if !seen.insert(desktop_name.clone()) {
            continue;
        }

        if let Some(desktop_path) = find_desktop_file(&desktop_name)
            && let Some(mut app_info) = parse_desktop_file(&desktop_path)
        {
            // Show the desktop id alongside the name so entries resolved
            // from associations are distinguishable in the Open With popup.
            app_info.name = format!("{} ({})", app_info.name, desktop_name);
            results.push(app_info);
        }
    }
}

/// Add all desktop filenames in a directory to the blacklist
fn blacklist_desktop_files(dir: &Path, blacklist: &mut HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "desktop")
            && let Some(filename) = path.file_name()
        {
            blacklist.insert(filename.to_string_lossy().to_string());
        }
    }
}

/// Check if a directory is a data directory (not config)
fn is_data_directory(dir: &Path) -> bool {
    let data_home = get_xdg_data_home();
    let data_dirs = get_xdg_data_dirs();

    dir.starts_with(&data_home) || data_dirs.iter().any(|d| dir.starts_with(d))
}

/// Checks whether the desktop entry at `path` declares `mimetype` in its
/// `[Desktop Entry]` `MimeType` key.
fn desktop_file_declares_mime(path: &Path, mimetype: &str) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    let mut in_desktop_entry = false;
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        // Desktop entry syntax permits spaces around the `=` delimiter.
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "MimeType"
        {
            return value.split(';').any(|m| m.trim() == mimetype);
        }
    }
    false
}

/// Get applications for a file by looking up its MIME type on Linux
///
/// This function implements the XDG MIME apps specification for finding applications
/// associated with a file based on its MIME type. Candidates are collected from
/// every mimeapps.list in the XDG search order — desktop-specific files take
/// precedence simply by being visited first — and from desktop files declaring
/// the MIME type in the data directories; each desktop id yields at most one
/// entry.
pub fn get_apps_for_file_linux(path: &Path) -> Vec<AppInfo> {
    // Determine MIME type
    let mimetype = FileType::try_from_file(path)
        .ok()
        .and_then(|ft| ft.media_types().first().map(|s| s.to_string()))
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let mut results = Vec::new();
    let mut blacklist = HashSet::new();
    // Desktop ids already added to `results`: deduplication is keyed on the
    // id, not the display name, so associations and directory scans cannot
    // produce duplicate entries.
    let mut seen = HashSet::new();
    // Data directories already scanned for desktop files.
    let mut scanned_dirs = HashSet::new();
    // Data directory whose desktop files still need to be scanned; the scan
    // is deferred until every mimeapps.list inside it has been parsed.
    let mut pending_scan: Option<PathBuf> = None;

    for mimeapps_path in get_mimeapps_paths() {
        let scan_group = mimeapps_path
            .parent()
            .filter(|dir| is_data_directory(dir))
            .map(Path::to_path_buf);

        // Scan a data directory only after every mimeapps.list file inside
        // it (the desktop-specific and generic variants) has been parsed:
        // the scan blacklists the directory's desktop files, and that
        // blacklist must not block associations declared by a sibling
        // mimeapps.list in the same directory.
        if pending_scan.as_ref() != scan_group.as_ref() {
            scan_data_dir(
                pending_scan.take(),
                &mimetype,
                &mut blacklist,
                &mut scanned_dirs,
                &mut seen,
                &mut results,
            );
            pending_scan = scan_group;
        }

        // Every mimeapps.list in the search order contributes defaults,
        // additions and removals; a file's own removals also suppress its
        // own candidates, matching the same-file semantics the default
        // resolver enforces.
        let (defaults, mut added, removed) = parse_mimeapps_file(&mimeapps_path, &mimetype);

        // Process added/default associations by finding their desktop files.
        // Candidates only: defaults first, then added associations.
        added.extend(defaults);

        // Add "Removed Associations" to blacklist
        blacklist.extend(removed);

        process_added_associations(added, &blacklist, &mut seen, &mut results);
    }
    // Flush the last deferred data-directory scan.
    scan_data_dir(
        pending_scan.take(),
        &mimetype,
        &mut blacklist,
        &mut scanned_dirs,
        &mut seen,
        &mut results,
    );

    results
}

/// Scan `dir` (when present and not scanned yet) for desktop files declaring
/// `mimetype`, then blacklist the directory's desktop files so
/// lower-precedence data directories cannot re-add the same desktop ids.
fn scan_data_dir(
    dir: Option<PathBuf>,
    mimetype: &str,
    blacklist: &mut HashSet<String>,
    scanned_dirs: &mut HashSet<PathBuf>,
    seen: &mut HashSet<String>,
    results: &mut Vec<AppInfo>,
) {
    let Some(dir) = dir else { return };
    if !scanned_dirs.insert(dir.clone()) {
        return;
    }
    process_desktop_files(&dir, mimetype, blacklist, seen, results);
    blacklist_desktop_files(&dir, blacklist);
}

/// Resolve the user-configured default application for `path` per the XDG
/// mime-apps spec: walk mimeapps.list candidates in precedence order and
/// return the first entry from `[Default Applications]` that is still
/// effectively associated with the MIME type and whose desktop file exists.
///
/// Effective association is computed by merging `[Default Applications]` and
/// `[Added Associations]` across all candidates while applying removals:
/// removals from a higher-precedence file (or the same file) suppress both
/// same-file and lower-precedence associations. A default candidate must also
/// remain associated — either through an `[Added Associations]` entry or by
/// declaring the MIME type in its desktop file — before it is accepted; added
/// associations and MIME-discovered handlers are never chosen as the default
/// themselves. Callers may fall back to [`get_apps_for_file_linux`] when this
/// returns `None`.
pub fn get_default_app_for_file_linux(path: &Path) -> Option<AppInfo> {
    let mimetype = FileType::try_from_file(path)
        .ok()
        .and_then(|ft| ft.media_types().first().map(|s| s.to_string()))
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let mut removed = HashSet::new();
    let mut associated = HashSet::new();
    // Added associations scoped to the applications directory they came
    // from: a system-data addition must not validate a higher-precedence
    // user desktop entry just because it shares the desktop id. Entries
    // from config-scope mimeapps.list files apply to any resolved file.
    let mut added_global = HashSet::new();
    let mut added_in_dir: HashMap<String, HashSet<PathBuf>> = HashMap::new();
    let mut default_candidates: Vec<String> = Vec::new();

    for mimeapps_path in get_mimeapps_paths() {
        let (defaults, added, removals) = parse_mimeapps_file(&mimeapps_path, &mimetype);
        // Additions from data-directory mimeapps.list files (the deprecated
        // location) only validate desktop files inside that same data
        // directory; config-scope files apply everywhere.
        let source_dir = mimeapps_path.parent().filter(|dir| is_data_directory(dir));

        // Removals apply to same-file and lower-precedence associations.
        removed.extend(removals);
        for desktop_id in defaults.iter().chain(added.iter()) {
            if !removed.contains(desktop_id) {
                associated.insert(desktop_id.clone());
            }
        }
        for desktop_id in added {
            if removed.contains(&desktop_id) {
                continue;
            }
            match source_dir {
                Some(dir) => {
                    added_in_dir
                        .entry(desktop_id)
                        .or_default()
                        .insert(dir.to_path_buf());
                }
                None => {
                    added_global.insert(desktop_id);
                }
            }
        }
        for desktop_id in defaults {
            if associated.contains(&desktop_id) && !default_candidates.contains(&desktop_id) {
                default_candidates.push(desktop_id);
            }
        }
    }

    for desktop_id in default_candidates {
        if let Some(desktop_path) = find_desktop_file(&desktop_id) {
            // A default candidate must still be associated with the MIME
            // type: through an added association (config-scope anywhere, or
            // data-scope in the resolved file's own directory), or by
            // declaring the type in its desktop file.
            let still_associated = added_global.contains(&desktop_id)
                || desktop_path.parent().is_some_and(|dir| {
                    added_in_dir
                        .get(&desktop_id)
                        .is_some_and(|scopes| scopes.contains(dir))
                })
                || desktop_file_declares_mime(&desktop_path, &mimetype);
            if !still_associated {
                continue;
            }
            if let Some(app_info) = parse_desktop_file(&desktop_path) {
                return Some(app_info);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;

    /// Serializes the tests that mutate the XDG environment: nextest runs
    /// every test in its own process, but a plain multi-threaded
    /// `cargo test` run would otherwise execute them concurrently in a
    /// single process and race on the environment.
    static XDG_ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_parse_mimeapps_file() {
        let mimeapps_content = r#"[Default Applications]
application/pdf=evince.desktop
image/vnd.djvu=evince.desktop
text/plain=sublime_text.desktop
text/x-markdown=sublime_text.desktop
application/x-shellscript=sublime_text.desktop
text/x-java=sublime_text.desktop
inode/x-empty=sublime_text.desktop
text/x-tex=sublime_text.desktop
text/x-ruby=sublime_text.desktop
text/x-python=sublime_text.desktop
text/x-readme=sublime_text.desktop
application/x-ruby=sublime_text.desktop
text/html=firefox.desktop
text/rhtml=sublime_text.desktop
image/png=gthumb.desktop
image/jpeg=gthumb.desktop
x-scheme-handler/http=firefox.desktop
x-scheme-handler/https=firefox.desktop
x-scheme-handler/ftp=firefox.desktop
x-scheme-handler/chrome=firefox.desktop
application/x-extension-htm=firefox.desktop
application/x-extension-html=firefox.desktop
application/x-extension-shtml=firefox.desktop
application/xhtml+xml=firefox.desktop
application/x-extension-xhtml=firefox.desktop
application/x-extension-xht=firefox.desktop
video/ogg=mplayer.desktop
video/x-msvideo=mplayer.desktop
audio/mpeg=mplayer.desktop
video/quicktime=mplayer.desktop
video/webm=mplayer.desktop
video/x-flv=mplayer.desktop
video/mp4=mplayer.desktop
application/ogg=mplayer.desktop
audio/x-flac=mplayer.desktop
audio/mp4=mplayer.desktop
application/x-flash-video=mplayer.desktop

[Added Associations]
application/pdf=evince.desktop;
x-scheme-handler/http=firefox.desktop;
x-scheme-handler/https=firefox.desktop;
x-scheme-handler/ftp=firefox.desktop;
x-scheme-handler/chrome=firefox.desktop;
text/html=firefox.desktop;
application/x-extension-htm=firefox.desktop;
application/x-extension-html=firefox.desktop;
application/x-extension-shtml=firefox.desktop;
application/xhtml+xml=firefox.desktop;
application/x-extension-xhtml=firefox.desktop;
application/x-extension-xht=firefox.desktop;
"#;

        // Create a temporary file
        let temp_dir = std::env::temp_dir();
        let temp_file = temp_dir.join("test_mimeapps.list");
        {
            let mut file = fs::File::create(&temp_file).unwrap();
            file.write_all(mimeapps_content.as_bytes()).unwrap();
        }

        // Test parsing application/pdf - should appear in both Default and Added
        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "application/pdf");
        assert_eq!(defaults, vec!["evince.desktop"]);
        assert_eq!(added, vec!["evince.desktop"]);
        assert!(removed.is_empty());

        // Test parsing text/html - appears in both sections
        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "text/html");
        assert_eq!(defaults, vec!["firefox.desktop"]);
        assert_eq!(added, vec!["firefox.desktop"]);
        assert!(removed.is_empty());

        // Test parsing text/plain - only in Default Applications
        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "text/plain");
        assert_eq!(defaults, vec!["sublime_text.desktop"]);
        assert!(added.is_empty());
        assert!(removed.is_empty());

        // Test parsing x-scheme-handler/https - appears in both sections
        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "x-scheme-handler/https");
        assert_eq!(defaults, vec!["firefox.desktop"]);
        assert_eq!(added, vec!["firefox.desktop"]);
        assert!(removed.is_empty());

        // Test parsing non-existent mimetype
        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "application/nonexistent");
        assert!(defaults.is_empty());
        assert!(added.is_empty());
        assert!(removed.is_empty());

        // Clean up
        let _ = fs::remove_file(temp_file);
    }

    #[test]
    fn test_parse_mimeapps_file_with_removed_associations() {
        let mimeapps_content = r#"[Default Applications]
application/pdf=evince.desktop

[Added Associations]
application/pdf=okular.desktop;

[Removed Associations]
application/pdf=xpdf.desktop;
"#;

        let temp_dir = std::env::temp_dir();
        let temp_file = temp_dir.join("test_mimeapps_removed.list");
        {
            let mut file = fs::File::create(&temp_file).unwrap();
            file.write_all(mimeapps_content.as_bytes()).unwrap();
        }

        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "application/pdf");
        assert_eq!(defaults, vec!["evince.desktop"]);
        assert_eq!(added, vec!["okular.desktop"]);
        assert_eq!(removed, vec!["xpdf.desktop"]);

        // Clean up
        let _ = fs::remove_file(temp_file);
    }

    #[test]
    fn test_parse_mimeapps_file_multiple_apps() {
        let mimeapps_content = r#"[Added Associations]
image/jpeg=gimp.desktop;gthumb.desktop;eog.desktop;
"#;

        let temp_dir = std::env::temp_dir();
        let temp_file = temp_dir.join("test_mimeapps_multiple.list");
        {
            let mut file = fs::File::create(&temp_file).unwrap();
            file.write_all(mimeapps_content.as_bytes()).unwrap();
        }

        let (defaults, added, removed) = parse_mimeapps_file(&temp_file, "image/jpeg");
        assert!(defaults.is_empty());
        assert_eq!(added.len(), 3);
        assert_eq!(added[0], "gimp.desktop");
        assert_eq!(added[1], "gthumb.desktop");
        assert_eq!(added[2], "eog.desktop");
        assert!(removed.is_empty());

        // Clean up
        let _ = fs::remove_file(temp_file);
    }

    /// End-to-end test for [`get_default_app_for_file_linux`] precedence:
    /// desktop-specific mimeapps.list wins over the generic one, removed
    /// defaults from higher-precedence files suppress lower-precedence ones,
    /// and added associations are never chosen as the default.
    ///
    /// Mutates XDG env vars, so it relies on nextest's one-process-per-test
    /// isolation (CI and local runs both use nextest).
    #[test]
    fn test_get_default_app_for_file_precedence() {
        use std::process::id;

        let _env_guard = XDG_ENV_TEST_LOCK.lock().unwrap();

        let temp = std::env::temp_dir().join(format!("kiorg_default_test_{}", id()));
        let config_home = temp.join("config");
        let data_home = temp.join("data");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(data_home.join("applications")).unwrap();

        // Desktop entries. evince/okular/declares_pdf declare their MIME
        // types; the foo entries declare none.
        for (id_str, name, extra) in [
            (
                "evince_default.desktop",
                "Evince Default",
                "MimeType=application/pdf;\n",
            ),
            (
                "okular_added.desktop",
                "Okular Added",
                "MimeType=text/html;image/png;\n",
            ),
            ("foo_removed.desktop", "Foo Removed", ""),
            ("foo_hidden.desktop", "Foo Hidden", "Hidden=true\n"),
            (
                "declares_pdf.desktop",
                "Declares PDF",
                // Spaced delimiter on purpose: desktop entry syntax permits
                // spaces around `=`, and the parser must tolerate it.
                "MimeType = application/pdf\n",
            ),
            ("nodeclares.desktop", "No Declaration", ""),
        ] {
            fs::write(
                data_home.join("applications").join(id_str),
                format!("[Desktop Entry]\nName={name}\n{extra}Exec={id_str} %f\n"),
            )
            .unwrap();
        }

        // Desktop-specific file (XDG_CURRENT_DESKTOP=example): pdf default.
        fs::write(
            config_home.join("example-mimeapps.list"),
            "[Default Applications]\napplication/pdf=evince_default.desktop\n",
        )
        .unwrap();

        // Generic file: same-file removal of the first pdf default, html
        // default candidates, an added-only type that must never become a
        // default, and a png chain exercising Hidden=true and same-file
        // removal skips.
        fs::write(
            config_home.join("mimeapps.list"),
            "[Default Applications]\napplication/pdf=foo_removed.desktop\ntext/html=foo_removed.desktop;okular_added.desktop\nimage/png=foo_hidden.desktop;foo_removed.desktop;okular_added.desktop\n\n[Removed Associations]\nimage/png=foo_removed.desktop\n\n[Added Associations]\napplication/octet-stream=okular_added.desktop\n",
        )
        .unwrap();

        // Isolate system XDG dirs: an inherited /etc/xdg or /usr/share
        // mimeapps.list could otherwise register a default for the
        // octet-stream assertion below.
        let sys_dirs = temp.join("sysdirs");
        fs::create_dir_all(&sys_dirs).unwrap();

        // SAFETY: nextest runs every test in its own process, so mutating the
        // process environment here cannot race with other tests (CI and local
        // runs both use nextest).
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &config_home);
            std::env::set_var("XDG_DATA_HOME", &data_home);
            std::env::set_var("XDG_CONFIG_DIRS", &sys_dirs);
            std::env::set_var("XDG_DATA_DIRS", &sys_dirs);
            std::env::set_var("XDG_CURRENT_DESKTOP", "example");
        }

        // A sniffable pdf file
        let pdf = temp.join("probe.pdf");
        fs::write(&pdf, b"%PDF-1.4 minimal").unwrap();

        // Desktop-specific default wins even though the generic file lists
        // another default.
        let app = get_default_app_for_file_linux(&pdf).expect("pdf default should resolve");
        assert_eq!(app.name, "Evince Default");

        // Removed-skip: html's first default candidate is removed by the
        // desktop-specific file, so the next candidate resolves.
        fs::write(
            config_home.join("example-mimeapps.list"),
            "[Default Applications]\napplication/pdf=evince_default.desktop\n\n[Removed Associations]\ntext/html=foo_removed.desktop\n",
        )
        .unwrap();
        let html = temp.join("probe.html");
        fs::write(&html, b"<html></html>").unwrap();
        let app = get_default_app_for_file_linux(&html).expect("html default should resolve");
        assert_eq!(app.name, "Okular Added");

        // Same-file removal + Hidden=true: the png candidates skip the hidden
        // entry, then the removed one, and land on the next candidate.
        let png = temp.join("probe.png");
        fs::write(&png, b"\x89PNG\r\n\x1a\nminimal").unwrap();
        let app = get_default_app_for_file_linux(&png).expect("png default should resolve");
        assert_eq!(app.name, "Okular Added");

        // Added-only type never becomes a default.
        let bin = temp.join("probe.kiorgxyz");
        fs::write(&bin, [0xff, 0x00, 0x01, 0x02]).unwrap();
        assert!(get_default_app_for_file_linux(&bin).is_none());

        // Effective-association check: a default candidate that neither
        // declares the MIME type nor appears in [Added Associations] is
        // skipped in favor of the next candidate.
        fs::write(
            config_home.join("example-mimeapps.list"),
            "[Default Applications]\napplication/pdf=nodeclares.desktop;declares_pdf.desktop\n",
        )
        .unwrap();

        // A system-data addition of nodeclares.desktop for PDF must not
        // validate the user-data copy (which declares nothing): the addition
        // only applies to desktop files inside its own data directory.
        let sys_apps = sys_dirs.join("applications");
        fs::create_dir_all(&sys_apps).unwrap();
        fs::write(
            sys_apps.join("mimeapps.list"),
            "[Added Associations]\napplication/pdf=nodeclares.desktop\n",
        )
        .unwrap();

        let app = get_default_app_for_file_linux(&pdf).expect("pdf default should resolve");
        assert_eq!(app.name, "Declares PDF");

        // Clean up
        let _ = fs::remove_dir_all(temp);
    }

    /// End-to-end test for [`get_apps_for_file_linux`]: every mimeapps.list
    /// in the search order contributes candidates (a non-existent
    /// desktop-specific file must not shadow the generic one), a desktop id
    /// resolved from an association is not added again by a directory scan,
    /// an association from a data-directory mimeapps.list is not blocked by
    /// that directory's own file blacklist, and a same-file removal
    /// suppresses the file's own candidates.
    ///
    /// Mutates XDG env vars, so it relies on nextest's one-process-per-test
    /// isolation (CI and local runs both use nextest) and on
    /// [`XDG_ENV_TEST_LOCK`] to stay safe under a plain multi-threaded
    /// `cargo test` run.
    #[test]
    fn test_get_apps_for_file_merges_levels_and_dedups() {
        use std::process::id;

        let _env_guard = XDG_ENV_TEST_LOCK.lock().unwrap();

        let temp = std::env::temp_dir().join(format!("kiorg_apps_test_{}", id()));
        let config_home = temp.join("config");
        let data_home = temp.join("data");
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(data_home.join("applications")).unwrap();

        // editor and banned declare the MIME type (reachable through the
        // directory scan); viewer and bystander do not (only reachable
        // through an association).
        for (id_str, name, extra) in [
            ("editor.desktop", "Editor", "MimeType=text/markdown;\n"),
            ("banned.desktop", "Banned", "MimeType=text/markdown;\n"),
            ("viewer.desktop", "Viewer", ""),
            ("bystander.desktop", "Bystander", ""),
        ] {
            fs::write(
                data_home.join("applications").join(id_str),
                format!("[Desktop Entry]\nName={name}\n{extra}Exec={id_str} %U\n"),
            )
            .unwrap();
        }

        // Desktop-specific file (XDG_CURRENT_DESKTOP=example): viewer is
        // the default.
        fs::write(
            config_home.join("example-mimeapps.list"),
            "[Default Applications]\ntext/markdown=viewer.desktop\n",
        )
        .unwrap();
        // Generic file: editor is the default, viewer an added association
        // (both files must contribute), and banned is simultaneously
        // defaulted and removed, so the same-file removal must win.
        fs::write(
            config_home.join("mimeapps.list"),
            "[Default Applications]\ntext/markdown=editor.desktop;banned.desktop\n\n[Added Associations]\ntext/markdown=viewer.desktop;\n\n[Removed Associations]\ntext/markdown=banned.desktop;\n",
        )
        .unwrap();
        // Data-directory file: bystander is associated from the deprecated
        // location inside the applications directory itself.
        fs::write(
            data_home.join("applications").join("mimeapps.list"),
            "[Added Associations]\ntext/markdown=bystander.desktop;\n",
        )
        .unwrap();

        // Isolate system XDG dirs.
        let sys_dirs = temp.join("sysdirs");
        fs::create_dir_all(&sys_dirs).unwrap();

        // SAFETY: nextest runs every test in its own process, and
        // XDG_ENV_TEST_LOCK serializes the environment-mutating tests under
        // plain `cargo test`, so this cannot race with other tests.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &config_home);
            std::env::set_var("XDG_DATA_HOME", &data_home);
            std::env::set_var("XDG_CONFIG_DIRS", &sys_dirs);
            std::env::set_var("XDG_DATA_DIRS", &sys_dirs);
            std::env::set_var("XDG_CURRENT_DESKTOP", "example");
        }

        // A sniffable markdown file
        let md = temp.join("probe.md");
        fs::write(&md, b"# minimal markdown").unwrap();

        let names =
            |apps: Vec<AppInfo>| -> Vec<String> { apps.iter().map(|a| a.name.clone()).collect() };

        // All three mimeapps.list files are parsed while the
        // desktop-specific one exists: viewer (desktop-specific default),
        // editor (generic default), bystander (data-directory added
        // association, not blocked by the directory's file blacklist).
        // banned is suppressed by its same-file removal, and the directory
        // scan must not add editor a second time.
        let apps = get_apps_for_file_linux(&md);
        assert_eq!(
            names(apps),
            vec![
                "Viewer (viewer.desktop)",
                "Editor (editor.desktop)",
                "Bystander (bystander.desktop)"
            ]
        );

        // With the desktop-specific file removed but XDG_CURRENT_DESKTOP
        // still set, the generic file must still be parsed: the missing
        // desktop-specific variant must not claim the directory.
        fs::remove_file(config_home.join("example-mimeapps.list")).unwrap();
        let apps = get_apps_for_file_linux(&md);
        assert_eq!(
            names(apps),
            vec![
                "Viewer (viewer.desktop)",
                "Editor (editor.desktop)",
                "Bystander (bystander.desktop)"
            ]
        );

        // Without a desktop env at all, the same entries are resolved and
        // the directory scan still cannot duplicate editor (regression:
        // this used to yield a third, bare "Editor" entry).
        unsafe {
            std::env::remove_var("XDG_CURRENT_DESKTOP");
        }
        let apps = get_apps_for_file_linux(&md);
        assert_eq!(
            names(apps),
            vec![
                "Viewer (viewer.desktop)",
                "Editor (editor.desktop)",
                "Bystander (bystander.desktop)"
            ]
        );

        // Clean up
        let _ = fs::remove_dir_all(temp);
    }
}
