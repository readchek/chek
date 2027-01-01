//! Builds every source crate in the current Cargo project and copies the
//! components into a repository folder.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

const TARGET: &str = "wasm32-wasip2";

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    target_directory: PathBuf,
    workspace_root: PathBuf,
}

/// The folder, at the workspace root, of older components to keep
/// publishing for servers too old for the new builds.
const PREVIOUS: &str = "previous";

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    manifest_path: PathBuf,
    targets: Vec<Target>,
}

impl Package {
    /// The component's crate name, for a crate that builds one.
    fn component(&self) -> Option<&str> {
        self.targets
            .iter()
            .find(|t| t.crate_types.iter().any(|c| c == "cdylib"))
            .map(|library| library.name.as_str())
    }
}

impl Metadata {
    fn read() -> Result<Self, String> {
        let output = Command::new("cargo")
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .output()
            .map_err(no_cargo)?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = message.trim().trim_start_matches("error: ");
            return Err(if message.contains("could not find `Cargo.toml`") {
                "this folder has no source; go to a source's folder, or start one with `chek ext new my-source`".to_owned()
            } else {
                message.to_owned()
            });
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("couldn't read cargo metadata: {e}"))
    }

    fn built(&self, component: &str) -> PathBuf {
        self.target_directory
            .join(TARGET)
            .join("release")
            .join(format!("{}.wasm", component.replace('-', "_")))
    }
}

const NO_SOURCES: &str = "no crate here builds a cdylib; sources need `crate-type = [\"cdylib\"]`";

fn no_cargo(error: std::io::Error) -> String {
    format!("couldn't run cargo ({error}); install Rust from https://rustup.rs")
}

/// Whether Rust can build for WebAssembly. Cargo's own error says so too, but
/// only after compiling for a while, and among others.
fn has_target() -> bool {
    Command::new("rustc")
        .args(["--print", "target-libdir", "--target", TARGET])
        .output()
        // Unsure counts as yes, and leaves it to cargo.
        .map_or(true, |output| {
            !output.status.success()
                || Path::new(String::from_utf8_lossy(&output.stdout).trim()).is_dir()
        })
}

fn cargo_build(args: &[&str]) -> Result<(), String> {
    if !has_target() {
        return Err(format!(
            "Rust can't build for {TARGET} yet; run `rustup target add {TARGET}`"
        ));
    }
    let status = Command::new("cargo")
        .args(["build", "--release", "--target", TARGET])
        .args(args)
        .status()
        .map_err(no_cargo)?;
    if !status.success() {
        return Err("the source didn't build; cargo says why above".to_owned());
    }
    Ok(())
}

/// Builds one source and returns its component: the crate named `name`, or
/// without a name the crate in this folder, or the only one there is.
pub fn build_one(name: Option<&str>) -> Result<PathBuf, String> {
    let metadata = Metadata::read()?;
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    let sources: Vec<(&Package, &str)> = metadata
        .packages
        .iter()
        .filter_map(|package| Some((package, package.component()?)))
        .collect();
    let chosen = match (name, &sources[..]) {
        (_, []) => return Err(NO_SOURCES.to_owned()),
        (None, [only]) => Some(only),
        (Some(name), _) => sources.iter().find(|(package, _)| package.name == name),
        (None, _) => sources
            .iter()
            .find(|(package, _)| package.manifest_path.parent() == Some(&here)),
    };
    let Some((package, component)) = chosen else {
        let names: Vec<&str> = sources.iter().map(|(p, _)| p.name.as_str()).collect();
        return Err(format!(
            "say which source with --source <crate>: {}",
            names.join(", ")
        ));
    };
    cargo_build(&["--package", &package.name])?;
    Ok(metadata.built(component))
}

#[derive(Deserialize)]
struct Target {
    name: String,
    crate_types: Vec<String>,
}

/// Builds the sources and leaves one `<crate>-<version>.wasm` per source in
/// `out`, replacing what an earlier build left there, along with every
/// component in the workspace's `previous` folder.
pub fn build(out: &Path) -> Result<(), String> {
    cargo_build(&[])?;
    let metadata = Metadata::read()?;

    std::fs::create_dir_all(out).map_err(|e| format!("couldn't create {}: {e}", out.display()))?;
    for entry in std::fs::read_dir(out).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let stale = path.extension().is_some_and(|e| e == "wasm")
            || path.file_name().is_some_and(|n| n == "index.json");
        if stale {
            std::fs::remove_file(&path)
                .map_err(|e| format!("couldn't remove {}: {e}", path.display()))?;
        }
    }

    let mut copied = 0;
    for package in &metadata.packages {
        let Some(component) = package.component() else {
            continue;
        };
        let built = metadata.built(component);
        // The version in the name keeps a cached older component from being
        // mistaken for a new one.
        let published = out.join(format!("{}-{}.wasm", package.name, package.version));
        std::fs::copy(&built, &published)
            .map_err(|e| format!("couldn't copy {}: {e}", built.display()))?;
        copied += 1;
    }
    if copied == 0 {
        return Err(NO_SOURCES.to_owned());
    }

    // Builds kept from before a contract change, so servers that can't run
    // the new ones still get one they can. The index lists them as
    // `previous`.
    let previous = metadata.workspace_root.join(PREVIOUS);
    if previous.is_dir() {
        for entry in std::fs::read_dir(&previous)
            .map_err(|e| e.to_string())?
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "wasm") {
                let published = out.join(entry.file_name());
                if published.exists() {
                    return Err(format!(
                        "{} has the same name as a new build; remove it from {PREVIOUS}/",
                        path.display()
                    ));
                }
                std::fs::copy(&path, &published)
                    .map_err(|e| format!("couldn't copy {}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}
