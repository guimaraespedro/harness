//! Claude Code (`claude`). M0: plain launch. Hooks + status come in M1.

use harness_core::{Adapter, LaunchOpts, SpawnSpec};
use std::collections::BTreeMap;
use std::path::Path;

pub struct Claude;

impl Adapter for Claude {
    fn id(&self) -> &str {
        "claude"
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        Ok(SpawnSpec {
            program: "claude".into(),
            args: opts.args.clone(),
            env: BTreeMap::new(),
            cwd: opts.cwd.clone(),
        })
    }

    fn resume(&self, native_id: &str, cwd: &Path) -> Option<SpawnSpec> {
        Some(SpawnSpec {
            program: "claude".into(),
            args: vec!["--resume".into(), native_id.into()],
            env: BTreeMap::new(),
            cwd: cwd.to_path_buf(),
        })
    }
}
