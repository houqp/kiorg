#[cfg(not(any(test, feature = "testing")))]
pub use open::{that as open_that, with as open_with};

/// Parses a desktop entry `Exec` value into a launchable `(program, args)`
/// pair: tokens are split with quote awareness (double/single quotes and
/// backslash escapes, per the desktop entry spec), field-code tokens (`%f`,
/// `%u`, ...) are dropped — callers append the file path themselves — and
/// `%%` escapes are collapsed to `%`. Returns `None` when nothing launchable
/// remains (unbalanced quotes, no tokens at all, or every token was a field
/// code).
pub fn parse_desktop_exec(exec: &str) -> Option<(String, Vec<String>)> {
    let tokens = shlex::split(exec)?;
    let mut fields = tokens
        .into_iter()
        .filter(|token| !token.starts_with('%'))
        .map(|token| token.replace("%%", "%"));
    let program = fields.next()?;
    Some((program, fields.collect()))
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

    #[test]
    fn test_parse_desktop_exec_strips_field_codes() {
        assert_eq!(
            parse_desktop_exec("code %u"),
            Some(("code".to_string(), vec![]))
        );
        assert_eq!(
            parse_desktop_exec("app %u %f"),
            Some(("app".to_string(), vec![]))
        );
    }

    #[test]
    fn test_parse_desktop_exec_keeps_regular_args() {
        assert_eq!(
            parse_desktop_exec("firefox --new-window %u"),
            Some(("firefox".to_string(), vec!["--new-window".to_string()]))
        );
        assert_eq!(
            parse_desktop_exec("vi -c \"set nu\" %f"),
            Some((
                "vi".to_string(),
                vec!["-c".to_string(), "set nu".to_string()]
            ))
        );
    }

    #[test]
    fn test_parse_desktop_exec_quoted_program_path() {
        // Regression: naive whitespace splitting turned `"/opt/My` into the
        // program name, with the quote included.
        assert_eq!(
            parse_desktop_exec("\"/opt/My Editor/editor\" %f"),
            Some(("/opt/My Editor/editor".to_string(), vec![]))
        );
    }

    #[test]
    fn test_parse_desktop_exec_escaped_quotes_and_percent() {
        assert_eq!(
            parse_desktop_exec("app \"a \\\"b\\\" c\""),
            Some(("app".to_string(), vec!["a \"b\" c".to_string()]))
        );
        assert_eq!(
            parse_desktop_exec("app --fmt=100%% %u"),
            Some(("app".to_string(), vec!["--fmt=100%".to_string()]))
        );
    }

    #[test]
    fn test_parse_desktop_exec_invalid() {
        // Unbalanced quote.
        assert_eq!(parse_desktop_exec("app \"unclosed"), None);
        // Empty / whitespace only.
        assert_eq!(parse_desktop_exec(""), None);
        assert_eq!(parse_desktop_exec("   "), None);
        // Nothing left after dropping field codes.
        assert_eq!(parse_desktop_exec("%f"), None);
    }
}
