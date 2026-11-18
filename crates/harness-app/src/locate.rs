//! Finding the `harness` program, which runs the daemon (and the hooks agents call).

use harness_client::{find_on_path, is_executable};
use std::path::{Path, PathBuf};

/// Environment variable naming the `harness` program to use (tests, development).
pub const HARNESS_BIN_ENV: &str = "HARNESS_BIN";

/// The `harness` program: `$HARNESS_BIN`, else the copy inside the app
/// (`harness.app/Contents/MacOS/harness`, always the same version as the app), else
/// `harness` on the login shell's `PATH`, else `~/.cargo/bin/harness`.
pub fn harness_exe(app_exe: Option<&Path>, login_path: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(HARNESS_BIN_ENV).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(dir) = app_exe.and_then(Path::parent) {
        let bundled = dir.join("harness");
        if is_executable(&bundled) {
            return Some(bundled);
        }
    }
    if let Some(p) = find_on_path("harness", login_path) {
        return Some(p);
    }
    let cargo = dirs::home_dir()?.join(".cargo/bin/harness");
    is_executable(&cargo).then_some(cargo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn prefers_the_copy_next_to_the_app() {
        if std::env::var_os(HARNESS_BIN_ENV).is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let macos = dir.path().join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        let app = macos.join("harness-app");
        let bundled = macos.join("harness");
        std::fs::write(&bundled, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bundled, std::fs::Permissions::from_mode(0o755)).unwrap();
        let elsewhere = dir.path().join("bin");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let on_path = elsewhere.join("harness");
        std::fs::write(&on_path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&on_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = elsewhere.display().to_string();

        assert_eq!(harness_exe(Some(&app), Some(&path)), Some(bundled.clone()));
        std::fs::remove_file(&bundled).unwrap();
        assert_eq!(harness_exe(Some(&app), Some(&path)), Some(on_path));
    }
}
