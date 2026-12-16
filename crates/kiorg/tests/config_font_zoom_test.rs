use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

// Helper function to create a config.toml file with custom TOML content
fn create_config_file(config_dir: &PathBuf, toml_content: &str) {
    fs::create_dir_all(config_dir).unwrap();
    fs::write(config_dir.join("config.toml"), toml_content).unwrap();
}

#[test]
fn test_font_zoom_parses_successfully() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[font]
zoom = 1.5
"#;
    create_config_file(&config_dir, toml_content);

    let config = kiorg::config::load_config_with_override(Some(&config_dir)).unwrap();
    assert!(config.font.is_some(), "font config should be present");
    let font = config.font.unwrap();
    assert_eq!(font.zoom, Some(1.5), "font zoom should be parsed");
}

#[test]
fn test_font_zoom_missing_is_none() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[layout]
preview = 0.5
"#;
    create_config_file(&config_dir, toml_content);

    let config = kiorg::config::load_config_with_override(Some(&config_dir)).unwrap();
    assert!(config.font.is_none(), "font config should default to None");
}

#[test]
fn test_font_zoom_out_of_range_is_rejected() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[font]
zoom = 10.0
"#;
    create_config_file(&config_dir, toml_content);

    let config_result = kiorg::config::load_config_with_override(Some(&config_dir));
    assert!(
        config_result.is_err(),
        "Should return an error for out-of-range font zoom"
    );

    let error = config_result.unwrap_err();
    assert!(
        matches!(error, kiorg::config::ConfigError::ValueError(..)),
        "Should be a ValueError, got: {error:?}"
    );
}

#[test]
fn test_font_zoom_is_applied_on_startup() {
    let config_temp_dir = tempdir().unwrap();
    let config_dir = config_temp_dir.path().to_path_buf();

    let toml_content = r#"
[font]
zoom = 1.5
"#;
    create_config_file(&config_dir, toml_content);

    let workspace_temp_dir = tempdir().unwrap();
    let ctx = egui::Context::default();
    let cc = eframe::CreationContext::_new_kittest(ctx);

    let _app = kiorg::Kiorg::new(
        &cc,
        Some(workspace_temp_dir.path().to_path_buf()),
        Some(config_dir),
    )
    .expect("app should start with a valid font zoom config");

    // set_zoom_factor takes effect at the start of the next pass, so run one
    cc.egui_ctx.begin_pass(egui::RawInput::default());

    assert_eq!(
        cc.egui_ctx.pixels_per_point(),
        1.5,
        "zoom factor from config should be applied to the egui context"
    );
    let _ = cc.egui_ctx.end_pass();
}
