//! One module per agent CLI. Nothing outside this crate knows a CLI's flags, config
//! files or hook formats. Adding a CLI = one module here + one line in `Registry::load`.

pub mod claude;
pub mod claude_chat;
pub mod codex;
pub mod custom;
pub mod gemini;
pub mod mcp_util;
pub mod opencode;
pub mod shell;

use harness_core::Adapter;
use std::path::Path;
use std::sync::Arc;

/// All adapters the daemon knows about: built-ins plus custom tools from `config.json`.
#[derive(Clone, Default)]
pub struct Registry {
    adapters: Vec<Arc<dyn Adapter>>,
}

impl Registry {
    /// Built-in adapters plus custom tools from the given config file (if it exists).
    pub fn load(config_file: &Path) -> anyhow::Result<Self> {
        let mut reg = Self::default();
        reg.register(Arc::new(claude::Claude));
        reg.register(Arc::new(codex::Codex));
        reg.register(Arc::new(gemini::Gemini));
        reg.register(Arc::new(opencode::OpenCode));
        reg.register(Arc::new(shell::Shell));
        for tool in custom::load_config(config_file)? {
            reg.register(Arc::new(tool));
        }
        Ok(reg)
    }

    /// Add an adapter; a later adapter with the same id replaces an earlier one (so a
    /// custom tool can override a built-in).
    pub fn register(&mut self, adapter: Arc<dyn Adapter>) {
        self.adapters.retain(|a| a.id() != adapter.id());
        self.adapters.push(adapter);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Adapter>> {
        self.adapters.iter().find(|a| a.id() == id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<dyn Adapter>> {
        self.adapters.clone()
    }

    pub fn ids(&self) -> Vec<String> {
        self.adapters.iter().map(|a| a.id().to_string()).collect()
    }
}
