use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use owo_mux_app::config_watcher::ConfigDirWatcher;
use owo_mux_app::owod_client::EchoSuppressor;
use owo_mux_core::{
    LogLevel, LoggerConfig, MUX_LOG_SERVICE_ID, OWO_SHARED_CONFIG_FILE_NAME, OwoLogger, REDACTED,
    load_shared_logging_config_from_config_dir,
};

fn scratch_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!(
            "test-logging-reload-{label}-{}-{nonce}",
            std::process::id()
        ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn kqueue_owo_toml_logging_reload_updates_mux_jsonl_level_live_and_redacts_adr0002()
-> Result<(), Box<dyn std::error::Error>> {
    let root = scratch_dir("kqueue")?;
    let cfg_dir = root.join("config");
    let log_dir = root.join("logs");
    fs::create_dir_all(&cfg_dir)?;
    let owo_toml = cfg_dir.join(OWO_SHARED_CONFIG_FILE_NAME);
    fs::write(&owo_toml, "[logging]\nlevel = \"info\"\n")?;

    let (initial_cfg, err) = load_shared_logging_config_from_config_dir(&cfg_dir);
    assert!(err.is_none());
    assert_eq!(initial_cfg.effective_mux_level(), LogLevel::Info);

    let logger = Arc::new(OwoLogger::new(LoggerConfig {
        service: MUX_LOG_SERVICE_ID.into(),
        level: initial_cfg.effective_mux_level(),
        log_dir: Some(log_dir.clone()),
        max_file_bytes: 1024 * 1024,
        max_rotated_files: 3,
        env_override: None,
    })?);

    // Filtered out while level is info
    logger.log(
        LogLevel::Debug,
        "mux::input::ime",
        "input.key_drop",
        serde_json::Map::new(),
    )?;
    assert!(!logger.log_path().exists());

    let (tx, rx) = mpsc::channel::<LogLevel>();
    let watcher_cfg_dir = cfg_dir.clone();
    let watcher_logger = Arc::clone(&logger);
    let echo = Arc::new(Mutex::new(EchoSuppressor::new()));
    let _watcher = ConfigDirWatcher::spawn(
        cfg_dir.clone(),
        echo,
        Arc::new(move |event| {
            if event.file == OWO_SHARED_CONFIG_FILE_NAME {
                let (cfg, _) = load_shared_logging_config_from_config_dir(&watcher_cfg_dir);
                let next = cfg.effective_mux_level();
                watcher_logger.set_level(next);
                let _ = tx.send(next);
            }
        }),
    )?;

    fs::write(
        &owo_toml,
        "[logging]\nlevel = \"warn\"\n\n[logging.services]\nmux = \"debug\"\n",
    )?;

    let reloaded = rx.recv_timeout(Duration::from_secs(3))?;
    assert_eq!(reloaded, LogLevel::Debug);
    assert_eq!(logger.effective_level(), LogLevel::Debug);

    let mut fields = serde_json::Map::new();
    fields.insert(
        "focused_pane".into(),
        serde_json::Value::String("center".into()),
    );
    fields.insert(
        "key_kind".into(),
        serde_json::Value::String("printable".into()),
    );
    fields.insert("ime_composing".into(), serde_json::Value::Bool(false));
    fields.insert("handled".into(), serde_json::Value::Bool(true));
    fields.insert(
        "clipboard".into(),
        serde_json::Value::String("super-secret-paste".into()),
    );
    fields.insert(
        "characters".into(),
        serde_json::Value::String("typed-password".into()),
    );
    logger.log(LogLevel::Debug, "mux::input", "input.key_down", fields)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&log_dir)?.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            fs::metadata(logger.log_path())?.permissions().mode() & 0o777,
            0o600
        );
    }

    let raw = fs::read_to_string(logger.log_path())?;
    let parsed: serde_json::Value = serde_json::from_str(raw.trim())?;
    assert_eq!(parsed["service"], "mux");
    assert_eq!(parsed["level"], "debug");
    assert_eq!(parsed["event"], "input.key_down");
    assert_eq!(parsed["fields"]["clipboard"], REDACTED);
    assert_eq!(parsed["fields"]["characters"], REDACTED);
    assert!(!raw.contains("super-secret-paste"));
    assert!(!raw.contains("typed-password"));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}
