use std::path::PathBuf;

/// State for an in-progress inline rename.
pub struct Rename {
    pub original_path: PathBuf,
    pub original_name: String,
    pub new_name: String,
}

/// Keep invalid path separators in the selection when retrying a rename.
pub(crate) fn editable_stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.contains(is_invalid_filename_char) => stem,
        _ => name,
    }
}

/// Explains why `name` cannot be used as a single file or directory name.
///
/// Separators have to be rejected before `Path::join`. A slash is a directory
/// boundary, so the rename either fails because that directory is missing or
/// moves the entry into another directory.
pub(crate) fn invalid_filename_message(name: &str) -> Option<String> {
    let label = match name.chars().find(|&c| is_invalid_filename_char(c))? {
        '\0' => "null".to_string(),
        c if c.is_control() => format!("'{}'", c.escape_default()),
        c => format!("'{c}'"),
    };
    Some(format!(
        "Cannot rename: {label} is not allowed in a file name. Remove it and try again."
    ))
}

fn is_invalid_filename_char(c: char) -> bool {
    // `is_separator` is `/` on Unix and `/` or `\` on Windows.
    if c == '\0' || std::path::is_separator(c) {
        return true;
    }
    #[cfg(windows)]
    {
        // https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file
        matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c <= '\x1f'
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editable_stem_keeps_invalid_characters_selected() {
        assert_eq!(editable_stem("subdir/name.txt"), "subdir/name");
        assert_eq!(editable_stem("sub.dir/name"), "sub.dir/name");
        assert_eq!(editable_stem(".hidden"), ".hidden");
    }

    #[cfg(windows)]
    #[test]
    fn windows_rejects_only_ascii_controls_below_space() {
        assert!(is_invalid_filename_char('\x1f'));
        assert!(!is_invalid_filename_char('\x7f'));
        assert!(!is_invalid_filename_char('\u{85}'));
    }
}
