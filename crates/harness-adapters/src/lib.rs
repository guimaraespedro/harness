//! One module per agent CLI. Nothing outside this crate knows a CLI's flags.

pub mod claude;
pub mod custom;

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
        for tool in custom::load_config(config_file)? {
            reg.register(Arc::new(tool));
        }
        Ok(reg)
    }

    /// Add an adapter; a later adapter with the same id replaces an earlier one.
    pub fn register(&mut self, adapter: Arc<dyn Adapter>) {
        self.adapters.retain(|a| a.id() != adapter.id());
        self.adapters.push(adapter);
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Adapter>> {
        self.adapters.iter().find(|a| a.id() == id).cloned()
    }

    pub fn ids(&self) -> Vec<String> {
        self.adapters.iter().map(|a| a.id().to_string()).collect()
    }
}
