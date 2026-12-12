//! Let npx resolve/install the requested package, then replace the stdio helper with
//! its executable. This keeps npm's cache and tag resolution without a permanent npm
//! process per server. Unix npm bin links let us verify which package owns the binary.
use std::path::{Path, PathBuf};
use std::process::Command;

fn package_bin(spec: &str) -> Option<(&str, &'static str)> {
    let package = match spec.rsplit_once('@') {
        Some((name, version)) if !name.is_empty() => {
            if version != "latest" {
                let mut parts = version.split('.');
                for _ in 0..3 {
                    parts.next()?.parse::<u32>().ok()?;
                }
                if parts.next().is_some() {
                    return None;
                }
            }
            name
        }
        _ => spec,
    };
    let bin = match package {
        "@upstash/context7-mcp" => "context7-mcp",
        "@shopify/dev-mcp" => "shopify-dev-mcp",
        "@knip/mcp" => "knip-mcp",
        "rea-agents" => "rea-agents",
        _ => return None,
    };
    Some((package, bin))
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

pub(super) fn direct(original: &Command) -> Option<Command> {
    let program = Path::new(original.get_program());
    if program.file_name()? != "npx" || !(program.is_absolute() || program == Path::new("npx")) {
        return None;
    }
    let mut args = original.get_args();
    if !matches!(args.next()?.to_str()?, "-y" | "--yes") {
        return None;
    }
    let spec = args.next()?.to_str()?;
    let (package, bin) = package_bin(spec)?;
    // Only the package spec goes to the resolver. Keep server arguments (including
    // credentials) out of the npm script shell and stdin reserved for the MCP client.
    let directory = original.get_current_dir()?;
    let env = || original.get_envs().filter_map(|(key, value)| value.map(|v| (key, v)));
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
    let mut command = Command::new(verified_bin(path, package, bin)?);
    command.current_dir(directory).envs(env()).env("PATH", path).args(args);
    Some(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn only_known_servers_with_supported_specs_are_resolved() {
        for spec in
            ["@knip/mcp@0.0.37", "rea-agents@6.4.0", "@shopify/dev-mcp@latest", "@upstash/context7-mcp"]
        {
            assert!(package_bin(spec).is_some());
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
        let mut original = Command::new(npx);
        original.current_dir(root).env("TEST_VAR", "ok").args(["-y", "@knip/mcp@0.0.37", "--arg", "a b"]);
        let command = direct(&original).unwrap();
        assert_eq!(Path::new(command.get_program()).canonicalize().unwrap(), program.canonicalize().unwrap());
        assert_eq!(command.get_current_dir(), Some(root));
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["--arg", "a b"]);
        assert!(command.get_envs().any(|(k, v)| k == "TEST_VAR" && v.unwrap() == "ok"));
        assert!(verified_bin(bin.to_str().unwrap(), "@knip", "missing").is_none());
        std::fs::create_dir_all(root.join("node_modules/other")).unwrap();
        assert!(verified_bin(bin.to_str().unwrap(), "other", "knip-mcp").is_none());
    }
}
