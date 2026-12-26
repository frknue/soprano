//! Let npx resolve/install the requested package, then replace the stdio helper with
//! its executable. This keeps npm's cache and tag resolution without a permanent npm
//! process per server. Unix npm bin links let us verify which package owns the binary.
//!
//! Resolved paths are cached under `.runtime/npx-cache/` (always re-verified by `verified_bin`)
//! so subsequent chat launches skip spawning `npx` (which otherwise takes 0.5–10s per server).
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

/// Unversioned or `@latest` specs refresh once a day; exact `x.y.z` specs stay cached until removed.
const UNPINNED_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

fn package_bin(spec: &str) -> Option<(&str, &'static str, bool)> {
    let (package, pinned) = match spec.rsplit_once('@') {
        Some((name, version)) if !name.is_empty() => {
            if version == "latest" {
                (name, false)
            } else {
                let mut parts = version.split('.');
                for _ in 0..3 {
                    parts.next()?.parse::<u32>().ok()?;
                }
                if parts.next().is_some() {
                    return None;
                }
                (name, true)
            }
        }
        _ => (spec, false),
    };
    let bin = match package {
        "@upstash/context7-mcp" => "context7-mcp",
        "@shopify/dev-mcp" => "shopify-dev-mcp",
        "@knip/mcp" => "knip-mcp",
        "rea-agents" => "rea-agents",
        _ => return None,
    };
    Some((package, bin, pinned))
}

fn verified_bin(path: &str, package: &str, bin: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::split_paths(path).next()?;
    if !directory.is_absolute() || !directory.ends_with("node_modules/.bin") {
        return None;
    }
    let file = directory.join(bin);
    let meta = file.metadata().ok()?;
    let owner = directory.parent()?.join(package).canonicalize().ok()?;
    (meta.is_file() && meta.permissions().mode() & 0o111 != 0 && file.canonicalize().ok()?.starts_with(owner))
        .then_some(file)
}

fn cache_file(cache_dir: &Path, program: &Path, spec: &str) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(program.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(spec.as_bytes());
    let key = format!("{:x}", hash.finalize());
    cache_dir.join(format!("{}.txt", &key[..24]))
}

fn read_cached_path(cache_dir: &Path, program: &Path, spec: &str, pinned: bool) -> Option<String> {
    let file = cache_file(cache_dir, program, spec);
    if !pinned {
        let modified = fs::metadata(&file).ok()?.modified().ok()?;
        let age = SystemTime::now().duration_since(modified).ok()?;
        if age > UNPINNED_CACHE_TTL {
            return None;
        }
    }
    let raw = fs::read_to_string(&file).ok()?;
    let path = raw.trim_end_matches(['\n', '\r']);
    (!path.is_empty() && !path.contains(['\n', '\r'])).then(|| path.to_owned())
}

pub(super) fn direct(original: &Command, cache_dir: Option<&Path>) -> Option<Command> {
    let program = Path::new(original.get_program());
    if program.file_name()? != "npx" || !(program.is_absolute() || program == Path::new("npx")) {
        return None;
    }
    let mut args = original.get_args();
    if !matches!(args.next()?.to_str()?, "-y" | "--yes") {
        return None;
    }
    let spec = args.next()?.to_str()?;
    let (package, bin, pinned) = package_bin(spec)?;
    let directory = original.get_current_dir()?;
    let env = || original.get_envs().filter_map(|(key, value)| value.map(|v| (key, v)));

    if let Some(dir) = cache_dir
        && let Some(cached_path) = read_cached_path(dir, program, spec, pinned)
        && let Some(executable) = verified_bin(&cached_path, package, bin)
    {
        let mut command = Command::new(executable);
        command.current_dir(directory).envs(env()).env("PATH", cached_path).args(args);
        return Some(command);
    }

    // Only the package spec goes to the resolver. Keep server arguments (including
    // credentials) out of the npm script shell and stdin reserved for the MCP client.
    let output = Command::new(program)
        .envs(env())
        .current_dir(directory)
        .args(["-y", &format!("--package={spec}"), "--", "/usr/bin/printenv", "PATH"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = std::str::from_utf8(&output.stdout).ok()?.strip_suffix('\n')?;
    if path.contains(['\n', '\r']) {
        return None;
    }
    let executable = verified_bin(path, package, bin)?;
    if let Some(dir) = cache_dir {
        let _ = super::put(&cache_file(dir, program, spec), format!("{path}\n").as_bytes());
    }
    let mut command = Command::new(executable);
    command.current_dir(directory).envs(env()).env("PATH", path).args(args);
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_known_servers_with_supported_specs_are_resolved() {
        for (spec, expected_pinned) in [
            ("@knip/mcp@0.0.37", true),
            ("rea-agents@6.4.0", true),
            ("@shopify/dev-mcp@latest", false),
            ("@upstash/context7-mcp", false),
        ] {
            let (_, _, pinned) = package_bin(spec).expect("supported");
            assert_eq!(pinned, expected_pinned, "{spec}");
        }
        for spec in ["custom", "rea-agents@file:foo", "@knip/mcp@1.2.3-beta", "rea-agents@1.2.3.4"] {
            assert!(package_bin(spec).is_none());
        }
    }

    #[test]
    fn direct_launch_preserves_server_arguments_environment_and_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let bin = root.join("node_modules/.bin");
        let pkg = root.join("node_modules/@knip/mcp");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&pkg).unwrap();
        let program = pkg.join("cli.js");
        std::fs::write(&program, "").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&program, bin.join("knip-mcp")).unwrap();
        let npx = root.join("npx");
        std::fs::write(
            &npx,
            r#"#!/bin/sh
[ "$#" = 5 ] && [ "$2" = --package=@knip/mcp@0.0.37 ] && [ "$TEST_VAR" = ok ] || exit 1
echo "$PWD/node_modules/.bin:/usr/bin"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&npx, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut original = Command::new(&npx);
        original.current_dir(root).env("TEST_VAR", "ok").args(["-y", "@knip/mcp@0.0.37", "--arg", "a b"]);
        let cache = root.join("cache");
        let command = direct(&original, Some(&cache)).unwrap();
        assert_eq!(Path::new(command.get_program()).canonicalize().unwrap(), program.canonicalize().unwrap());
        assert_eq!(command.get_current_dir(), Some(root));
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--arg", "a b"]);
        assert!(command.get_envs().any(|(k, v)| k == "TEST_VAR" && v.unwrap() == "ok"));
        assert!(verified_bin(bin.to_str().unwrap(), "@knip", "missing").is_none());
        std::fs::create_dir_all(root.join("node_modules/other")).unwrap();
        assert!(verified_bin(bin.to_str().unwrap(), "other", "knip-mcp").is_none());

        // Second lookup uses the disk cache and succeeds even if npx would fail.
        std::fs::write(&npx, "#!/bin/sh\nexit 99\n").unwrap();
        let cached = direct(&original, Some(&cache)).unwrap();
        assert_eq!(Path::new(cached.get_program()).canonicalize().unwrap(), program.canonicalize().unwrap());
        assert_eq!(cached.get_args().collect::<Vec<_>>(), ["--arg", "a b"]);
    }
}
