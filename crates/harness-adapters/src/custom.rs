//! Custom tools defined in `~/.harness/config.json`:
//!
//! ```json
//! { "tools": { "aider": {
//!     "command": "aider",
//!     "args": ["--no-auto-commits"],
//!     "resume_args": ["--restore-chat-history"],
//!     "model_args": ["--model", "{model}"],
//!     "prompt_args": ["--message", "{prompt}"]
//! } } }
//! ```
//!
//! Only `command` is required. `{id}` in `resume_args` is replaced by the tool's own
//! session id. Custom tools have no hooks: their status comes from output activity.

use harness_core::{Adapter, LaunchOpts, SpawnSpec};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomToolConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Arguments to resume a conversation; `{id}` is replaced by the tool's own session id.
    /// Without it the tool can't be resumed.
    #[serde(default)]
    pub resume_args: Option<Vec<String>>,
    /// Arguments that pick a model; `{model}` is replaced by the model name. Without it,
    /// a requested model is an error.
    #[serde(default)]
    pub model_args: Option<Vec<String>>,
    /// Arguments that pass a first prompt; `{prompt}` is replaced by the prompt. Without
    /// it, a first prompt is an error.
    #[serde(default)]
    pub prompt_args: Option<Vec<String>>,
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
    let mut tools = Vec::new();
    for (id, config) in cfg.tools {
        if id.is_empty() || id.chars().any(char::is_whitespace) {
            anyhow::bail!(
                "invalid {}: tool name `{id}` must be non-empty without spaces",
                path.display()
            );
        }
        if config.command.trim().is_empty() {
            anyhow::bail!(
                "invalid {}: tool `{id}` has an empty `command`",
                path.display()
            );
        }
        tools.push(CustomTool { id, config });
    }
    Ok(tools)
}

fn fill(template: &[String], key: &str, value: &str) -> Vec<String> {
    template.iter().map(|a| a.replace(key, value)).collect()
}

impl CustomTool {
    /// `args`, then model, then the user's extra args, then the prompt.
    fn build_args(&self, opts: &LaunchOpts, mut args: Vec<String>) -> anyhow::Result<Vec<String>> {
        if let Some(model) = &opts.model {
            let Some(t) = &self.config.model_args else {
                anyhow::bail!(
                    "custom tool `{}` has no `model_args` in config.json, so a model can't be chosen",
                    self.id
                );
            };
            args.extend(fill(t, "{model}", model));
        }
        args.extend(opts.args.iter().cloned());
        if let Some(prompt) = &opts.prompt {
            let Some(t) = &self.config.prompt_args else {
                anyhow::bail!(
                    "custom tool `{}` has no `prompt_args` in config.json, so it can't be given a first prompt",
                    self.id
                );
            };
            args.extend(fill(t, "{prompt}", prompt));
        }
        Ok(args)
    }
}

impl Adapter for CustomTool {
    fn id(&self) -> &str {
        &self.id
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        let args = self.build_args(opts, self.config.args.clone())?;
        Ok(SpawnSpec {
            program: self.config.command.clone(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    fn resume(&self, native_id: &str, opts: &LaunchOpts) -> Option<SpawnSpec> {
        let resume = self.config.resume_args.as_ref()?;
        let mut args = self.config.args.clone();
        args.extend(fill(resume, "{id}", native_id));
        let opts = LaunchOpts {
            prompt: None,
            ..opts.clone()
        };
        let args = self.build_args(&opts, args).ok()?;
        Some(SpawnSpec {
            program: self.config.command.clone(),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, json: &str) -> std::path::PathBuf {
        let path = dir.join("config.json");
        std::fs::write(&path, json).unwrap();
        path
    }

    #[test]
    fn loads_tools_and_substitutes_resume_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"tools":{"fake":{"command":"/bin/fake","args":["-q"],"resume_args":["--resume","{id}"]}}}"#,
        );
        let tools = load_config(&path).unwrap();
        assert_eq!(tools.len(), 1);
        let t = &tools[0];
        assert_eq!(t.id(), "fake");
        let opts = LaunchOpts {
            cwd: "/tmp".into(),
            ..Default::default()
        };
        let spec = t.resume("xyz", &opts).unwrap();
        assert_eq!(spec.args, vec!["-q", "--resume", "xyz"]);
        assert!(!spec.launch_hooks);
    }

    #[test]
    fn model_and_prompt_templates() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"tools":{"aider":{"command":"aider","args":["--x"],
                "model_args":["--model","{model}"],"prompt_args":["--message={prompt}"]},
               "plain":{"command":"plain"}}}"#,
        );
        let tools = load_config(&path).unwrap();
        let opts = LaunchOpts {
            cwd: "/tmp".into(),
            args: vec!["--extra".into()],
            model: Some("sonnet".into()),
            prompt: Some("fix it".into()),
            ..Default::default()
        };
        let aider = tools.iter().find(|t| t.id == "aider").unwrap();
        assert_eq!(
            aider.launch(&opts).unwrap().args,
            ["--x", "--model", "sonnet", "--extra", "--message=fix it"]
        );
        // No resume_args: can't resume.
        assert!(aider.resume("1", &opts).is_none());
        let plain = tools.iter().find(|t| t.id == "plain").unwrap();
        let err = plain.launch(&opts).unwrap_err().to_string();
        assert!(err.contains("model_args"), "{err}");
    }

    #[test]
    fn rejects_typos_and_bad_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            r#"{"tools":{"x":{"command":"x","resum_args":[]}}}"#,
        );
        assert!(load_config(&path).is_err());
        let path = write(dir.path(), r#"{"tools":{"a b":{"command":"x"}}}"#);
        assert!(load_config(&path).is_err());
    }

    #[test]
    fn missing_config_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_config(&dir.path().join("nope.json"))
            .unwrap()
            .is_empty());
    }
}
