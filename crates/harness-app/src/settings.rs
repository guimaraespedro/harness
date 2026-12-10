//! The settings popover (the gear at the bottom of the sidebar): changes one key of
//! `~/.harness/config.json`, keeping everything else in it (the same file holds custom
//! tools and other settings the user wrote by hand).

use std::path::Path;

/// Set `"chat"` (new Claude sessions open as a chat) in the config file. The rest of the
/// file is kept as it is; the old file is copied to `config.json.bak` first. A file that
/// isn't valid JSON is left alone (an error says so), so a typo there is never lost.
pub fn set_chat(config: &Path, on: bool) -> anyhow::Result<()> {
    set_key(config, "chat", serde_json::Value::Bool(on))
}

/// Set `"chat_mode"`: the permission mode new chats start in (the one last picked).
pub fn set_chat_mode(config: &Path, mode: &str) -> anyhow::Result<()> {
    set_key(
        config,
        "chat_mode",
        serde_json::Value::String(mode.to_string()),
    )
}

fn set_key(config: &Path, key: &str, value: serde_json::Value) -> anyhow::Result<()> {
    let mut doc = match std::fs::read_to_string(config) {
        Ok(text) if text.trim().is_empty() => serde_json::json!({}),
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
            anyhow::anyhow!(
                "{} isn't valid JSON ({e}); fix it first, harness won't overwrite it",
                config.display()
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(anyhow::anyhow!("reading {}: {e}", config.display())),
    };
    let Some(obj) = doc.as_object_mut() else {
        anyhow::bail!(
            "{} isn't a JSON object; harness won't overwrite it",
            config.display()
        );
    };
    if obj.get(key) == Some(&value) {
        return Ok(());
    }
    obj.insert(key.to_string(), value);
    if let Some(dir) = config.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if config.exists() {
        std::fs::copy(config, config.with_extension("json.bak"))?;
    }
    let tmp = config.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&doc)?)?;
    std::fs::rename(&tmp, config)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn read(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn keeps_the_rest_of_the_file_and_backs_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let before = json!({
            "tools": {"mine": {"command": "/bin/x"}},
            "notifications": {"bell": false},
        });
        std::fs::write(&config, before.to_string()).unwrap();
        set_chat(&config, false).unwrap();
        let mut want = before.clone();
        want["chat"] = json!(false);
        assert_eq!(read(&config), want);
        assert_eq!(read(&dir.path().join("config.json.bak")), before);
        set_chat(&config, true).unwrap();
        assert_eq!(read(&config)["chat"], json!(true));
        assert_eq!(read(&config)["tools"], before["tools"]);
        // It's what harness reads.
        assert!(harness_core::config::Settings::load(&config).unwrap().chat);
    }

    #[test]
    fn the_chat_mode_picked_last_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, r#"{"chat": true}"#).unwrap();
        set_chat_mode(&config, "auto").unwrap();
        assert_eq!(read(&config), json!({"chat": true, "chat_mode": "auto"}));
        let s = harness_core::config::Settings::load(&config).unwrap();
        assert_eq!(s.chat_mode.as_deref(), Some("auto"));
    }

    #[test]
    fn a_missing_file_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("home/config.json");
        set_chat(&config, false).unwrap();
        assert_eq!(read(&config), json!({"chat": false}));
        assert!(!dir.path().join("home/config.json.bak").exists());
    }

    #[test]
    fn a_broken_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, "{ \"tools\": oops").unwrap();
        let err = set_chat(&config, false).unwrap_err();
        assert!(err.to_string().contains("isn't valid JSON"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "{ \"tools\": oops"
        );
        std::fs::write(&config, "[1]").unwrap();
        assert!(set_chat(&config, false).is_err());
    }
}
