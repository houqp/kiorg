use std::path::Path;

#[cfg(not(any(test, feature = "testing")))]
pub use open::{that as open_that, with as open_with};

/// Parses a desktop entry `Exec` value into a launchable `(program, args)`
/// pair per the desktop entry spec: tokens are split with quote awareness;
/// single-file field codes (`%f`, `%F`, `%u`, `%U`) expand to `file` at their
/// original position; field codes that need launch context (`%i` icon, `%c`
/// name, `%k` desktop-file path) and deprecated ones are dropped; `%%`
/// collapses to `%`; unknown `%`-prefixed tokens are kept literally. When the
/// value has no file field code at all, `file` is appended so the handler
/// still receives it. Returns `None` when nothing launchable remains
/// (unbalanced quotes or no tokens at all).
pub fn parse_desktop_exec(exec: &str, file: &Path) -> Option<(String, Vec<String>)> {
    const FILE_FIELD_CODES: [&str; 4] = ["%f", "%F", "%u", "%U"];
    const DROPPED_FIELD_CODES: [&str; 9] = ["%d", "%D", "%n", "%N", "%i", "%c", "%k", "%v", "%m"];

    let tokens = shlex::split(exec)?;
    if tokens.is_empty() {
        return None;
    }
    let file_str = file.to_string_lossy().into_owned();

    let mut fields = Vec::with_capacity(tokens.len());
    let mut expanded_file = false;
    for token in tokens {
        if FILE_FIELD_CODES.contains(&token.as_str()) {
            fields.push(file_str.clone());
            expanded_file = true;
        } else if DROPPED_FIELD_CODES.contains(&token.as_str()) {
            // Needs launch context or deprecated: drop it.
        } else {
            fields.push(token.replace("%%", "%"));
        }
    }
    if !expanded_file {
        fields.push(file_str);
    }

    let mut parts = fields.into_iter();
    let program = parts.next()?;
    Some((program, parts.collect()))
}

#[cfg(any(test, feature = "testing"))]
pub mod mock_open {
    use std::sync::{Mutex, MutexGuard, OnceLock};

    static OPEN_WITH_CALLS: OnceLock<Mutex<Vec<OpenCall>>> = OnceLock::new();
    static OPEN_THAT_CALLS: OnceLock<Mutex<Vec<OpenCall>>> = OnceLock::new();
    static TEST_SERIALIZATION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn get_open_with_calls_storage() -> &'static Mutex<Vec<OpenCall>> {
        OPEN_WITH_CALLS.get_or_init(|| Mutex::new(Vec::new()))
    }

    fn get_open_that_calls_storage() -> &'static Mutex<Vec<OpenCall>> {
        OPEN_THAT_CALLS.get_or_init(|| Mutex::new(Vec::new()))
    }

    fn get_test_serialization_lock() -> &'static Mutex<()> {
        TEST_SERIALIZATION_LOCK.get_or_init(|| Mutex::new(()))
    }

    /// Acquires the test serialization lock to ensure tests don't interfere with each other.
    /// Returns a guard that holds the lock until dropped.
    pub fn acquire_open_test_lock() -> MutexGuard<'static, ()> {
        get_test_serialization_lock().lock().unwrap()
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct OpenCall {
        pub path: std::ffi::OsString,
        pub app: Option<String>,
    }

    pub fn get_open_with_calls() -> Vec<OpenCall> {
        let calls = get_open_with_calls_storage().lock().unwrap();
        calls.clone()
    }

    pub fn get_open_that_calls() -> Vec<OpenCall> {
        let calls = get_open_that_calls_storage().lock().unwrap();
        calls.clone()
    }

    pub fn clear_open_calls() {
        let mut with_calls = get_open_with_calls_storage().lock().unwrap();
        with_calls.clear();

        let mut that_calls = get_open_that_calls_storage().lock().unwrap();
        that_calls.clear();
    }

    pub fn open_with(
        path: impl AsRef<std::ffi::OsStr>,
        app: impl Into<String>,
    ) -> std::io::Result<()> {
        let mut calls = get_open_with_calls_storage().lock().unwrap();
        calls.push(OpenCall {
            path: path.as_ref().to_owned(),
            app: Some(app.into()),
        });

        Ok(())
    }

    pub fn open_that(path: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
        let mut calls = get_open_that_calls_storage().lock().unwrap();
        calls.push(OpenCall {
            path: path.as_ref().to_owned(),
            app: None,
        });

        Ok(())
    }
}

#[cfg(any(test, feature = "testing"))]
pub use mock_open::{
    acquire_open_test_lock, clear_open_calls, get_open_that_calls, get_open_with_calls, open_that,
    open_with,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn f() -> &'static Path {
        Path::new("/tmp/report.md")
    }

    #[test]
    fn test_parse_desktop_exec_expands_file_codes_in_place() {
        // Regression: the file argument must expand at the field code's
        // original position, not be appended at the end (`vim %f +42`).
        assert_eq!(
            parse_desktop_exec("vim %f +42", f()),
            Some((
                "vim".to_string(),
                vec!["/tmp/report.md".to_string(), "+42".to_string()]
            ))
        );
        assert_eq!(
            parse_desktop_exec("code %u", f()),
            Some(("code".to_string(), vec!["/tmp/report.md".to_string()]))
        );
        // Multiple file codes each expand.
        assert_eq!(
            parse_desktop_exec("app %f %F", f()),
            Some((
                "app".to_string(),
                vec!["/tmp/report.md".to_string(), "/tmp/report.md".to_string()]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_drops_context_field_codes() {
        // %i/%c/%k need launch context and deprecated ones are dropped; with
        // no file code left, the file is appended so the handler still gets it.
        assert_eq!(
            parse_desktop_exec("app %i %c %k", f()),
            Some(("app".to_string(), vec!["/tmp/report.md".to_string()]))
        );
    }

    #[test]
    fn test_parse_desktop_exec_keeps_regular_args() {
        assert_eq!(
            parse_desktop_exec("firefox --new-window %u", f()),
            Some((
                "firefox".to_string(),
                vec!["--new-window".to_string(), "/tmp/report.md".to_string()]
            ))
        );
        assert_eq!(
            parse_desktop_exec("vi -c \"set nu\" %f", f()),
            Some((
                "vi".to_string(),
                vec![
                    "-c".to_string(),
                    "set nu".to_string(),
                    "/tmp/report.md".to_string()
                ]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_quoted_program_path() {
        // Regression: naive whitespace splitting turned `"/opt/My` into the
        // program name, with the quote included.
        assert_eq!(
            parse_desktop_exec("\"/opt/My Editor/editor\" %f", f()),
            Some((
                "/opt/My Editor/editor".to_string(),
                vec!["/tmp/report.md".to_string()]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_escaped_quotes_and_percent() {
        assert_eq!(
            parse_desktop_exec("app \"a \\\"b\\\" c\" %u", f()),
            Some((
                "app".to_string(),
                vec!["a \"b\" c".to_string(), "/tmp/report.md".to_string()]
            ))
        );
        assert_eq!(
            parse_desktop_exec("app --fmt=100%% %u", f()),
            Some((
                "app".to_string(),
                vec!["--fmt=100%".to_string(), "/tmp/report.md".to_string()]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_preserves_percent_args_and_flatpak_markers() {
        // Regression for the %% finding: a bare %% argument is an escaped
        // literal percent, not a field code.
        assert_eq!(
            parse_desktop_exec("app --label %% %f", f()),
            Some((
                "app".to_string(),
                vec![
                    "--label".to_string(),
                    "%".to_string(),
                    "/tmp/report.md".to_string()
                ]
            ))
        );
        // Flatpak-style forwarding markers are ordinary tokens and survive.
        assert_eq!(
            parse_desktop_exec("flatpak run --command=vim org.vim.Vi %f", f()),
            Some((
                "flatpak".to_string(),
                vec![
                    "run".to_string(),
                    "--command=vim".to_string(),
                    "org.vim.Vi".to_string(),
                    "/tmp/report.md".to_string()
                ]
            ))
        );
        // Unknown %-tokens are kept literally rather than guessed away.
        assert_eq!(
            parse_desktop_exec("app --weird=%x", f()),
            Some((
                "app".to_string(),
                vec!["--weird=%x".to_string(), "/tmp/report.md".to_string()]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_appends_without_field_code() {
        assert_eq!(
            parse_desktop_exec("make-thumb", f()),
            Some(("make-thumb".to_string(), vec!["/tmp/report.md".to_string()]))
        );
    }

    #[test]
    fn test_parse_desktop_exec_invalid() {
        // Unbalanced quote.
        assert_eq!(parse_desktop_exec("app \"unclosed", f()), None);
        // Empty / whitespace only.
        assert_eq!(parse_desktop_exec("", f()), None);
        assert_eq!(parse_desktop_exec("   ", f()), None);
    }
}
