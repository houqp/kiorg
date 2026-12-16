use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

// Helper function to create a config.toml file with custom TOML content
fn create_config_file(config_dir: &PathBuf, toml_content: &str) {
    fs::create_dir_all(config_dir).unwrap();
    fs::write(config_dir.join("config.toml"), toml_content).unwrap();
}

#[test]
fn test_navigation_scrolloff_parses_successfully() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[navigation]
scrolloff = 5
"#;
    create_config_file(&config_dir, toml_content);

    let config = kiorg::config::load_config_with_override(Some(&config_dir)).unwrap();
    assert!(
        config.navigation.is_some(),
        "navigation config should be present"
    );
    assert_eq!(
        config.navigation.as_ref().unwrap().scrolloff,
        Some(5),
        "scrolloff should be parsed"
    );
    assert_eq!(
        config.scrolloff(),
        5,
        "accessor should return the configured value"
    );
}

#[test]
fn test_navigation_scrolloff_defaults_to_three() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[layout]
preview = 0.5
"#;
    create_config_file(&config_dir, toml_content);

    let config = kiorg::config::load_config_with_override(Some(&config_dir)).unwrap();
    assert!(
        config.navigation.is_none(),
        "navigation config should default to None"
    );
    assert_eq!(
        config.scrolloff(),
        kiorg::config::DEFAULT_SCROLLOFF,
        "missing scrolloff should fall back to the default"
    );
}

#[test]
fn test_navigation_scrolloff_zero_is_preserved() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[navigation]
scrolloff = 0
"#;
    create_config_file(&config_dir, toml_content);

    let config = kiorg::config::load_config_with_override(Some(&config_dir)).unwrap();
    assert_eq!(
        config.scrolloff(),
        0,
        "an explicit scrolloff = 0 must not fall back to the default"
    );
}

#[test]
fn test_navigation_scrolloff_negative_is_rejected() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[navigation]
scrolloff = -1
"#;
    create_config_file(&config_dir, toml_content);

    let config_result = kiorg::config::load_config_with_override(Some(&config_dir));
    assert!(
        config_result.is_err(),
        "Should return an error for a negative scrolloff"
    );

    let error = config_result.unwrap_err();
    assert!(
        matches!(error, kiorg::config::ConfigError::TomlError(..)),
        "Should be a TomlError, got: {error:?}"
    );
}
