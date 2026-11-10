//! Custom tools defined in `~/.harness/config.json`:
//!
//! ```json
//! { "tools": { "mytool": { "command": "/usr/bin/mytool", "args": ["--x"],
//!                          "resume_args": ["--resume", "{id}"] } } }
//! ```

use harness_core::{Adapter, LaunchOpts, SpawnSpec};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
pub struct CustomToolConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Arguments to resume a conversation; `{id}` is replaced by the tool's own session id.
    #[serde(default)]
    pub resume_args: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    tools: BTreeMap<String, CustomToolConfig>,
}

#[derive(Debug, Clone)]
pub struct CustomTool {
    pub id: String,
    pub config: CustomToolConfig,
}

/// Read custom tools from the config file. A missing file means no custom tools.
pub fn load_config(path: &Path) -> anyhow::Result<Vec<CustomTool>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(anyhow::anyhow!("reading {}: {e}", path.display())),
    };
    let cfg: ConfigFile = serde_json::from_str(&text)
        .map_err(|e| anyhow::anyhow!("invalid {}: {e}", path.display()))?;
    Ok(cfg
        .tools
        .into_iter()
        .map(|(id, config)| CustomTool { id, config })
        .collect())
}

impl Adapter for CustomTool {
    fn id(&self) -> &str {
        &self.id
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        let mut args = self.config.args.clone();
        args.extend(opts.args.iter().cloned());
        Ok(SpawnSpec {
            program: self.config.command.clone(),
            args,
            env: BTreeMap::new(),
            cwd: opts.cwd.clone(),
        })
    }

    fn resume(&self, native_id: &str, cwd: &Path) -> Option<SpawnSpec> {
        let resume = self.config.resume_args.as_ref()?;
        let mut args = self.config.args.clone();
        args.extend(resume.iter().map(|a| a.replace("{id}", native_id)));
        Some(SpawnSpec {
            program: self.config.command.clone(),
            args,
            env: BTreeMap::new(),
            cwd: cwd.to_path_buf(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_tools_and_substitutes_resume_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"tools":{"fake":{"command":"/bin/fake","args":["-q"],"resume_args":["--resume","{id}"]}}}"#,
        )
        .unwrap();
        let tools = load_config(&path).unwrap();
        assert_eq!(tools.len(), 1);
        let t = &tools[0];
        assert_eq!(t.id(), "fake");
        let spec = t.resume("xyz", Path::new("/tmp")).unwrap();
        assert_eq!(spec.args, vec!["-q", "--resume", "xyz"]);
    }

    #[test]
    fn missing_config_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_config(&dir.path().join("nope.json"))
            .unwrap()
            .is_empty());
    }
}
