//! Plain terminals (M6): the user's login shell in the project folder. No hooks, no
//! resume, no MCP servers, no model and no first prompt.
//!
//! The shell is `$HARNESS_SHELL_BIN` if set, else `$SHELL` from the environment of the
//! terminal that asked for it (or the daemon's own), else `/bin/zsh`. It runs as a login
//! shell (`-l`), like a new terminal tab in iTerm2 or Terminal.app.

use harness_core::{Adapter, LaunchOpts, SessionKind, SpawnSpec, TERMINAL_TOOL};

const FALLBACK_SHELL: &str = "/bin/zsh";

pub struct Shell;

impl Shell {
    fn program(opts: &LaunchOpts) -> String {
        let from_env = opts
            .env
            .get("SHELL")
            .cloned()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("SHELL").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| FALLBACK_SHELL.to_string());
        harness_core::program_override(TERMINAL_TOOL, &from_env)
    }
}

impl Adapter for Shell {
    fn id(&self) -> &str {
        TERMINAL_TOOL
    }

    fn kind(&self) -> SessionKind {
        SessionKind::Terminal
    }

    fn launch(&self, opts: &LaunchOpts) -> anyhow::Result<SpawnSpec> {
        if opts.model.is_some() {
            anyhow::bail!("a terminal has no model");
        }
        if opts.prompt.is_some() {
            anyhow::bail!("a terminal has no first prompt (type the command in it instead)");
        }
        let mut args = vec!["-l".to_string()];
        args.extend(opts.args.iter().cloned());
        Ok(SpawnSpec {
            program: Self::program(opts),
            args,
            cwd: opts.cwd.clone(),
            ..Default::default()
        })
    }

    /// A shell has no conversation to resume: harness starts a fresh one in the same
    /// folder instead.
    fn resume(&self, _native_id: &str, _opts: &LaunchOpts) -> Option<SpawnSpec> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn opts(env: &[(&str, &str)]) -> LaunchOpts {
        LaunchOpts {
            cwd: "/tmp/proj".into(),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>(),
            ..Default::default()
        }
    }

    #[test]
    fn runs_the_login_shell_from_the_clients_environment() {
        let spec = Shell.launch(&opts(&[("SHELL", "/bin/sh")])).unwrap();
        assert_eq!(spec.program, "/bin/sh");
        assert_eq!(spec.args, ["-l"]);
        assert_eq!(spec.cwd, std::path::Path::new("/tmp/proj"));
        assert!(!spec.launch_hooks);
        assert_eq!(Shell.kind(), SessionKind::Terminal);
        assert!(Shell.resume("x", &opts(&[])).is_none());
    }

    #[test]
    fn refuses_a_model_or_prompt() {
        let mut o = opts(&[("SHELL", "/bin/sh")]);
        o.model = Some("opus".into());
        assert!(Shell.launch(&o).is_err());
        let mut o = opts(&[("SHELL", "/bin/sh")]);
        o.prompt = Some("ls".into());
        assert!(Shell.launch(&o).is_err());
    }

    #[test]
    fn falls_back_to_zsh() {
        // An empty $SHELL counts as unset. (The daemon's own $SHELL is the next choice;
        // only check the fallback when the test process has none.)
        let spec = Shell.launch(&opts(&[("SHELL", " ")])).unwrap();
        if std::env::var("SHELL").map_or(true, |s| s.trim().is_empty())
            && std::env::var("HARNESS_SHELL_BIN").is_err()
        {
            assert_eq!(spec.program, FALLBACK_SHELL);
        } else {
            assert!(!spec.program.trim().is_empty());
        }
    }
}
