//! For a game's build script: the digest of the source its code is compiled from.
//!
//! A session's hello names the build by this digest and the package's digest. Runs of one source
//! then join each other, no matter what built them, and other runs are refused. See
//! ARCHITECTURE.md's Networking. A game's `build.rs` is
//!
//! ```no_run
//! fn main() -> Result<(), gg_api::Failure> {
//!     gg_api::build::emit()
//! }
//! ```
//!
//! and gg-engine's `game!` gives the digest to the game's app, as `.source(env!("GG_SOURCE"))`.
//!
//! For a Windows target built by MSVC, it links in version info named by [`Project::name`], and the
//! manifest's icon, if any. `GG_ICON` gives `main` the icon's path:
//! `.icon(include_bytes!(env!("GG_ICON")))`.
//!
//! # The digest
//!
//! Each file goes in by name and bytes, in name order. A name is the path from its workspace's
//! root, `/` between parts. For the `n`th workspace outside the game's that a path dependency
//! reaches, that path comes after `/<n>/`. So an engine checkout beside a game digests the same
//! wherever the two are. The digest reads:
//!
//! - `src/` except files starting `.`, then `build.rs` and `Cargo.toml`, of the game's package and
//!   of each package it reaches by a normal or build path dependency, on any target, as
//!   `cargo metadata --no-deps` lists them;
//! - the same of each package that the `[patch]` tables of the game's workspace's `Cargo.toml` and
//!   `.cargo/config.toml` name by path, and its C and C++ sources and headers anywhere but under
//!   names starting `.` and its `target/`, because a patched crate's code may lie outside its
//!   `src/`: Luau's C++, as the engine patches it in gg-engine's `vendor/luau0-src`, does. Its
//!   path dependencies are read as the game's are;
//! - the game's workspace's `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` and
//!   `.cargo/config.toml`, where present, and each outside workspace's `Cargo.toml`, which its
//!   packages inherit;
//! - `rustc -vV` except its `host` line; the features; and `CARGO_ENCODED_RUSTFLAGS` except
//!   `--remap-path-prefix` and its value.
//!
//! It leaves out what the simulation's bits don't depend on: the workspaces' places, the target,
//! the OS, the C and C++ compilers, the profile's optimization and debug info, and the paths that
//! `gg ship` remaps, which name the build machine's folders. CI's reference
//! hashes check this on each platform. The hello's engine tells debug from release.
//!
//! - Files outside `src/` only render, like shaders, or are the package's assets. The hello names
//!   the assets separately.
//! - A path dependency whose simulation code comes from outside its `src/` would have to be read
//!   too.
//! - A git dependency is read through `Cargo.lock`'s commit, and so is a `[patch]` to one. A
//!   `[patch]` that cargo takes from elsewhere, such as the user's own `.cargo/config.toml` or
//!   `--config`, isn't read: `cargo metadata --no-deps` lists no patches, so the digest reads
//!   them from the workspace's files.
//!
//! For gg-engine's build script, [`check_cxx_contract`] refuses C++ flags that would let Luau's
//! scripts give different bits on one platform than on another, and [`check_luau_patched`] a Luau
//! without the engine's patch.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::codes;
use crate::{Failure, Project};

mod resource;

/// For a game's build script: tells cargo its source digest and, with an icon, the icon.
///
/// It:
///
/// - sets `GG_SOURCE`, the digest in 16 hex digits;
/// - reruns when any file it reads changes, the manifest and icon among them;
/// - with an icon, sets `GG_ICON`, the icon's absolute path;
/// - for a Windows target built by MSVC, links `gg.res`, the resource file it writes in `OUT_DIR`.
///
/// # Errors
///
/// - `build.metadata`: cargo's environment, `cargo metadata` or `rustc -vV` isn't as it should be.
/// - `build.read`, naming the file it can't read.
/// - `project.read` or `project.bad`, as [`Project::read`] says.
/// - `build.icon`: the icon isn't a PNG of 256 by 256 pixels.
/// - `build.version`: Windows' version info can't hold the package's version.
/// - `build.write`: the resource file can't be written.
pub fn emit() -> Result<(), Failure> {
    let var = |name: &str| {
        env::var_os(name).ok_or_else(|| {
            let message = format!("cargo set no `{name}`, as it does for a build script");
            Failure::new(codes::BUILD_METADATA, message)
        })
    };
    let mut features: Vec<String> = env::vars_os()
        .filter_map(|(key, _)| Some(key.to_str()?.strip_prefix("CARGO_FEATURE_")?.to_owned()))
        .collect();
    features.sort();
    let dir = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let source = source(&Given {
        cargo: var("CARGO")?,
        rustc: var("RUSTC")?,
        dir: dir.clone(),
        package: var("CARGO_PKG_NAME")?.to_string_lossy().into_owned(),
        features,
        rustflags: var("CARGO_ENCODED_RUSTFLAGS")?
            .to_string_lossy()
            .into_owned(),
    })?;
    for path in &source.watched {
        println!("cargo::rerun-if-changed={}", path.display());
    }
    println!("cargo::rustc-env=GG_SOURCE={:016x}", source.digest);

    let project = Project::read(&dir)?;
    println!(
        "cargo::rerun-if-changed={}",
        dir.join(Project::FILE).display()
    );
    let icon = match project.icon_path(&dir) {
        Some(path) => {
            println!("cargo::rerun-if-changed={}", path.display());
            let png = fs::read(&path).map_err(|error| unreadable(&path, &error))?;
            check_icon(&path, &png)?;
            println!("cargo::rustc-env=GG_ICON={}", path.display());
            Some(png)
        }
        None => None,
    };
    let windows = var("CARGO_CFG_TARGET_OS")? == "windows";
    if windows && var("CARGO_CFG_TARGET_ENV")? == "msvc" {
        let version = var("CARGO_PKG_VERSION")?;
        let version = version.to_string_lossy();
        let resources = resource::resources(&project.name(), &version, icon.as_deref())?;
        let path = PathBuf::from(var("OUT_DIR")?).join("gg.res");
        fs::write(&path, resources).map_err(|error| {
            let message = format!("can't write {}: {error}", path.display());
            Failure::new(codes::BUILD_WRITE, message)
        })?;
        // link.exe takes a resource file the same way it takes an object.
        println!("cargo::rustc-link-arg-bins={}", path.display());
    }
    Ok(())
}

/// Checks that `png`, the icon at `path`, is a PNG of 256 by 256 pixels.
///
/// It reads only the signature and header chunk. Fails with `build.icon` if not.
fn check_icon(path: &Path, png: &[u8]) -> Result<(), Failure> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let header = (png.starts_with(SIGNATURE) && png.get(12..16) == Some(b"IHDR"))
        .then(|| png.get(16..24))
        .flatten();
    let size = header.map(|size| {
        let side =
            |at: usize| u32::from_be_bytes([size[at], size[at + 1], size[at + 2], size[at + 3]]);
        [side(0), side(4)]
    });
    match size {
        Some([256, 256]) => Ok(()),
        Some([width, height]) => {
            let message = format!(
                "the icon {} is {width} by {height} pixels, not 256 by 256, as Windows and macOS \
                 take a game's icon",
                path.display()
            );
            Err(Failure::new(codes::BUILD_ICON, message))
        }
        None => {
            let message = format!("the icon {} isn't a PNG", path.display());
            Err(Failure::new(codes::BUILD_ICON, message))
        }
    }
}

/// For gg-engine's build script: checks that Luau's C++ compiles for `target` on `host` with
/// `-ffp-contract=off`.
///
/// The flag fuses no multiplication into an addition, so scripts give the same bits everywhere.
/// Luau's C++ is mlua's, built through luau0-src and cc. `var` reads an environment variable.
///
/// The flag must come from `LUAU_CXXFLAGS`, the one variable whose change makes luau0-src rebuild
/// Luau. With its cargo metadata off, cc reports none of its own variables. cc 1.9 passes
/// luau0-src's flags, then its own variables' flags, and a flag's last instance wins. So none of
/// these variables, which cc passes in this order, may give another `-ffp-contract=`:
///
/// - `CXXFLAGS`;
/// - `HOST_CXXFLAGS` (`TARGET_CXXFLAGS` for a target other than the host);
/// - `CXXFLAGS_` and the target, first with its `-` and `.` as `_`, then as is.
///
/// Each variable splits at whitespace, as cc does unless `CC_SHELL_ESCAPED_FLAGS` is set. A target
/// built by MSVC passes: it takes no such flag, and fuses none by default.
///
/// Fails with `build.flags`, saying what to change.
pub fn check_cxx_contract(
    target: &str,
    host: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Result<(), Failure> {
    if target.ends_with("-msvc") {
        return Ok(());
    }
    const OFF: &str = "-ffp-contract=off";
    let kind = if target == host { "HOST" } else { "TARGET" };
    let names = [
        "LUAU_CXXFLAGS".to_owned(),
        "CXXFLAGS".to_owned(),
        format!("{kind}_CXXFLAGS"),
        format!("CXXFLAGS_{}", target.replace(['-', '.'], "_")),
        format!("CXXFLAGS_{target}"),
    ];
    // Each variable's last `-ffp-contract=`, in the order the compiler gets them.
    let flags: Vec<(&str, Option<String>)> = (names.iter())
        .map(|name| {
            let value = var(name).unwrap_or_default();
            let mut flags = value.split_ascii_whitespace();
            let last = flags.rfind(|flag| flag.starts_with("-ffp-contract="));
            (name.as_str(), last.map(str::to_owned))
        })
        .collect();
    let effect = "so that the compiler could fuse a script's multiplications into additions, and \
                  the script give other bits than on other platforms";
    if flags[0].1.as_deref() != Some(OFF) {
        let message = format!(
            "Luau's C++ would build for {target} without `{OFF}` in `LUAU_CXXFLAGS`, {effect}: set \
             `LUAU_CXXFLAGS = \"{OFF}\"` under `[env]` in the workspace's `.cargo/config.toml`, as \
             the engine's does, or end the `LUAU_CXXFLAGS` you set with the flag. It goes there \
             rather than in a `CXXFLAGS`, as Luau builds again when `LUAU_CXXFLAGS` changes, and \
             not when those do."
        );
        return Err(Failure::new(codes::BUILD_FLAGS, message));
    }
    let later = (flags[1..].iter().rev()).find_map(|(name, flag)| Some((name, flag.as_deref()?)));
    if let Some((name, flag)) = later
        && flag != OFF
    {
        let message = format!(
            "`{name}` gives `{flag}`, which cc passes Luau's compiler for {target} after \
             `LUAU_CXXFLAGS`, {effect}: take it out, and then run `cargo clean -p mlua-sys`, as \
             Luau doesn't build again when `{name}` changes."
        );
        return Err(Failure::new(codes::BUILD_FLAGS, message));
    }
    Ok(())
}

/// For gg-engine's build script: checks that Luau's C++ is the engine's patch of it, which
/// `patched` says, as luau0-src's `Build::GG_PATCHED` does. `engine` is gg-engine's directory.
///
/// The patch charges Luau's own work, such as `next`'s walk of empty slots, to a script's budget,
/// so a mod can't hang the run with it. Cargo takes a `[patch]` only from the root manifest of the
/// workspace it builds, so a game in a workspace of its own names it there.
///
/// # Errors
///
/// - `build.unpatched`: Luau's C++ is crates.io's. The message gives the line to add.
pub fn check_luau_patched(patched: bool, engine: &Path) -> Result<(), Failure> {
    if patched {
        return Ok(());
    }
    let vendored = engine.join("vendor").join("luau0-src");
    let vendored = vendored.to_string_lossy().replace('\\', "/");
    let message = format!(
        "Luau's C++ is crates.io's luau0-src, without the engine's patch, which charges Luau's own \
         work to a script's budget, so that a mod's loop can't hang the run: add \
         `[patch.crates-io]` with `luau0-src = {{ path = \"{vendored}\" }}` to the root \
         Cargo.toml of the workspace that builds the game, or `luau0-src = {{ git = \"<URL>\", \
         rev = \"<REVISION>\" }}` for an engine named by git, as `gg new` writes it."
    );
    Err(Failure::new(codes::BUILD_UNPATCHED, message))
}

/// What cargo tells a build script, for the digest.
struct Given {
    cargo: OsString,
    rustc: OsString,
    dir: PathBuf,
    package: String,
    /// The features as their variables name them, such as `CARGO_FEATURE_DEV`'s `DEV`, in order.
    features: Vec<String>,
    /// `CARGO_ENCODED_RUSTFLAGS`.
    rustflags: String,
}

/// The digest, and the files and directories it read, for cargo to watch.
struct Source {
    digest: u64,
    watched: Vec<PathBuf>,
}

/// A workspace, as `cargo metadata --no-deps` gives it.
#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    /// `dev`, `build`, or `None` for a normal one.
    kind: Option<String>,
    /// The package's directory, for a path dependency.
    path: Option<PathBuf>,
}

/// The digest of `given`'s package, as the module's docs describe it.
fn source(given: &Given) -> Result<Source, Failure> {
    // The game's workspace, then each workspace a path dependency reaches. This order numbers
    // their files' names.
    let mut workspaces = vec![metadata(&given.cargo, &given.dir)?];
    let mut files = BTreeMap::new();
    let mut watched = Vec::new();
    let mut seen = BTreeSet::new();
    let game = (workspaces[0].packages.iter()).position(|package| package.name == given.package);
    let Some(game) = game else {
        let message = format!("`cargo metadata` lists no package `{}`", given.package);
        return Err(Failure::new(codes::BUILD_METADATA, message));
    };
    // Each package to read, by its workspace's place in `workspaces`, its own place in that
    // workspace, and whether to read its C and C++ wherever they are, as for a patch.
    let mut packages = vec![(0, game, false)];
    let by = "the workspace's `[patch]` names";
    for dir in patched(&workspaces[0].workspace_root)? {
        let (at, index) = located(&given.cargo, &mut workspaces, &dir, by)?;
        packages.push((at, index, true));
    }
    while let Some((at, index, native)) = packages.pop() {
        let workspace = &workspaces[at];
        let (root, package) = (&workspace.workspace_root, &workspace.packages[index]);
        if !seen.insert((package.manifest_path.clone(), native)) {
            continue;
        }
        let prefix = prefix(at);
        let dir = package.manifest_path.parent().unwrap_or(root);
        read_dir(root, &prefix, &dir.join("src"), &mut files)?;
        watched.push(dir.join("src"));
        for file in [dir.join("build.rs"), package.manifest_path.clone()] {
            if file.is_file() {
                files.insert(format!("{prefix}{}", relative(root, &file)?), file.clone());
                watched.push(file);
            }
        }
        if native {
            // A patched crate's C or C++ may lie outside its `src/`, as Luau's does.
            read_native(root, &prefix, dir, true, &mut files)?;
            watched.push(dir.to_owned());
        }
        let by = format!("`{}` depends on", package.name);
        let paths: Vec<PathBuf> = (package.dependencies.iter())
            .filter(|dependency| dependency.kind.as_deref() != Some("dev"))
            .filter_map(|dependency| dependency.path.clone())
            .collect();
        for path in paths {
            let (at, index) = located(&given.cargo, &mut workspaces, &path, &by)?;
            packages.push((at, index, false));
        }
    }
    for (at, workspace) in workspaces.iter().enumerate() {
        // The game builds with its own workspace's lock, toolchain and cargo config. An outside
        // workspace adds only the `Cargo.toml` its packages inherit from.
        let names: &[&str] = if at == 0 {
            &[
                "Cargo.toml",
                "Cargo.lock",
                "rust-toolchain.toml",
                ".cargo/config.toml",
            ]
        } else {
            &["Cargo.toml"]
        };
        for name in names {
            let file = workspace.workspace_root.join(name);
            if file.is_file() {
                files.insert(format!("{}{name}", prefix(at)), file.clone());
                watched.push(file);
            }
        }
    }
    // A package that is its own workspace's root, as a patch may be, names its manifest twice.
    watched.sort();
    watched.dedup();

    let mut digest = Fnv::new();
    for (name, path) in &files {
        let bytes = fs::read(path).map_err(|error| unreadable(path, &error))?;
        digest.part(name.as_bytes());
        digest.part(&bytes);
    }
    digest.part(toolchain(&given.rustc)?.as_bytes());
    digest.part(&(given.features.len() as u64).to_le_bytes());
    for feature in &given.features {
        digest.part(feature.as_bytes());
    }
    digest.part(digested_flags(&given.rustflags).as_bytes());
    Ok(Source {
        digest: digest.0,
        watched,
    })
}

/// `rustflags`, `CARGO_ENCODED_RUSTFLAGS`, without `--remap-path-prefix` and its value, in either
/// form: one flag `--remap-path-prefix=FROM=TO`, or two.
///
/// The flags are separated by `\x1f`, as cargo encodes them.
fn digested_flags(rustflags: &str) -> String {
    const REMAP: &str = "--remap-path-prefix";
    let mut kept: Vec<&str> = Vec::new();
    let mut flags = rustflags.split('\x1f');
    while let Some(flag) = flags.next() {
        if flag == REMAP {
            flags.next();
        } else if !flag.starts_with(REMAP) || !flag[REMAP.len()..].starts_with('=') {
            kept.push(flag);
        }
    }
    kept.join("\x1f")
}

/// The places of the package in `dir`, as [`find`] gives them, after adding its workspace to
/// `workspaces` if they lack it. `by` says what names the package, for the error.
fn located(
    cargo: &OsStr,
    workspaces: &mut Vec<Metadata>,
    dir: &Path,
    by: &str,
) -> Result<(usize, usize), Failure> {
    if let Some(found) = find(workspaces, dir) {
        return Ok(found);
    }
    workspaces.push(metadata(cargo, dir)?);
    find(workspaces, dir).ok_or_else(|| {
        let message = format!(
            "{by} the package at {}, which `cargo metadata` there doesn't list",
            dir.display()
        );
        Failure::new(codes::BUILD_METADATA, message)
    })
}

/// The directories of the packages that `root`'s `Cargo.toml` and `.cargo/config.toml` patch by
/// path, in their `[patch]` tables, in the order the files list them.
///
/// Cargo reads a path there from `root`, the directory that holds the manifest and `.cargo`.
fn patched(root: &Path) -> Result<Vec<PathBuf>, Failure> {
    let mut dirs = Vec::new();
    for name in ["Cargo.toml", ".cargo/config.toml"] {
        let file = root.join(name);
        if !file.is_file() {
            continue;
        }
        let text = fs::read_to_string(&file).map_err(|error| unreadable(&file, &error))?;
        let document: toml_edit::DocumentMut = text.parse().map_err(|error| {
            let message = format!("can't read {} as TOML: {error}", file.display());
            Failure::new(codes::BUILD_METADATA, message)
        })?;
        let Some(registries) = document
            .get("patch")
            .and_then(toml_edit::Item::as_table_like)
        else {
            continue;
        };
        for (_, registry) in registries.iter() {
            let Some(patches) = registry.as_table_like() else {
                continue;
            };
            for (_, patch) in patches.iter() {
                let path = (patch.as_table_like())
                    .and_then(|patch| patch.get("path"))
                    .and_then(toml_edit::Item::as_str);
                if let Some(path) = path {
                    dirs.push(normalized(&root.join(path)));
                }
            }
        }
    }
    Ok(dirs)
}

/// `path` without its `.` and `..` parts, as cargo reads a path it's given, so that it matches the
/// paths `cargo metadata` lists.
fn normalized(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            part => normal.push(part),
        }
    }
    normal
}

/// The places of the package whose directory is `dir`: its workspace's among `workspaces`, and its
/// own in that workspace.
fn find(workspaces: &[Metadata], dir: &Path) -> Option<(usize, usize)> {
    workspaces.iter().enumerate().find_map(|(at, workspace)| {
        let mut packages = workspace.packages.iter();
        let index = packages.position(|package| package.manifest_path.parent() == Some(dir))?;
        Some((at, index))
    })
}

/// What the `at`th workspace's file names start with: nothing for the game's, else `/<at>/`.
///
/// The prefix starts with `/` because no path from a root does.
fn prefix(at: usize) -> String {
    if at == 0 {
        String::new()
    } else {
        format!("/{at}/")
    }
}

/// The workspace of the package in `dir`, by `cargo metadata --no-deps`.
///
/// `--no-deps` resolves no dependency, so it needs no network and takes no lock a build holds.
fn metadata(cargo: &OsStr, dir: &Path) -> Result<Metadata, Failure> {
    let failed = |why: String| {
        let message = format!("can't list the workspace's packages, `cargo metadata`: {why}");
        Failure::new(codes::BUILD_METADATA, message)
    };
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--no-deps",
            "--offline",
            "--format-version",
            "1",
        ])
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .output()
        .map_err(|error| failed(error.to_string()))?;
    if !output.status.success() {
        return Err(failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| failed(error.to_string()))
}

/// Adds each file under `dir` to `files`, except those starting `.`.
///
/// Each file is named by `prefix` and [`relative`].
fn read_dir(
    root: &Path,
    prefix: &str,
    dir: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Failure> {
    let entries = fs::read_dir(dir).map_err(|error| unreadable(dir, &error))?;
    for entry in entries {
        let path = entry.map_err(|error| unreadable(dir, &error))?.path();
        if path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        {
            continue;
        }
        if path.is_dir() {
            read_dir(root, prefix, &path, files)?;
        } else {
            files.insert(format!("{prefix}{}", relative(root, &path)?), path);
        }
    }
    Ok(())
}

/// The extensions of the C and C++ sources and headers a build script may compile.
const NATIVE: [&str; 9] = ["c", "cc", "cpp", "cxx", "h", "hh", "hpp", "hxx", "inl"];

/// Adds each C or C++ source or header under `dir` to `files` ([`NATIVE`]), except those under a
/// name starting `.`, and, where `top`, under `target` in `dir`, where cargo builds.
///
/// Each file is named by `prefix` and [`relative`]. Other files, such as an editor's backups or
/// docs, aren't read, so they can't make two builds of one commit name themselves differently.
fn read_native(
    root: &Path,
    prefix: &str,
    dir: &Path,
    top: bool,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Failure> {
    let entries = fs::read_dir(dir).map_err(|error| unreadable(dir, &error))?;
    for entry in entries {
        let path = entry.map_err(|error| unreadable(dir, &error))?.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        if name.as_encoded_bytes().starts_with(b".") || (top && name == "target") {
            continue;
        }
        if path.is_dir() {
            read_native(root, prefix, &path, false, files)?;
        } else if path
            .extension()
            .is_some_and(|extension| NATIVE.iter().any(|native| extension == *native))
        {
            files.insert(format!("{prefix}{}", relative(root, &path)?), path);
        }
    }
    Ok(())
}

/// `path`'s path from `root`, `/` between its parts, the same on every OS.
fn relative(root: &Path, path: &Path) -> Result<String, Failure> {
    let relative = path.strip_prefix(root).map_err(|_| {
        let message = format!(
            "{} isn't under the workspace's root, {}",
            path.display(),
            root.display()
        );
        Failure::new(codes::BUILD_METADATA, message)
    })?;
    let parts: Vec<_> = relative.iter().map(OsStr::to_string_lossy).collect();
    Ok(parts.join("/"))
}

/// `rustc -vV`'s answer (release, commit, LLVM's) except its `host` line, which names the OS.
fn toolchain(rustc: &OsStr) -> Result<String, Failure> {
    let failed = |why: String| {
        let message = format!("can't ask {} its version: {why}", rustc.display());
        Failure::new(codes::BUILD_METADATA, message)
    };
    let output =
        (Command::new(rustc).arg("-vV").output()).map_err(|error| failed(error.to_string()))?;
    if !output.status.success() {
        return Err(failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let text = String::from_utf8(output.stdout).map_err(|error| failed(error.to_string()))?;
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with("host:"))
        .collect();
    Ok(lines.join("\n"))
}

fn unreadable(path: &Path, error: &std::io::Error) -> Failure {
    Failure::new(
        codes::BUILD_READ,
        format!("can't read {}: {error}", path.display()),
    )
}

/// FNV-1a's 64 bits: small, and the same on every platform, because the digest must be.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    /// Digests `bytes` after their length, so the parts' boundaries are digested too.
    fn part(&mut self, bytes: &[u8]) {
        let len = (bytes.len() as u64).to_le_bytes();
        for &byte in len.iter().chain(bytes) {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's root manifest in [`workspace`], before the test changes it.
    const ENGINE: &str = "[workspace]\nmembers = [\"front\", \"core\"]\n\
                          exclude = [\"vendor/luau0-src\"]\nresolver = \"3\"\n";

    /// A workspace at `root`, where `game` is built by a script.
    ///
    /// `game` depends by path on `lib` and on `../engine`'s `front`, and only in its tests on
    /// `tested`. `front` depends on `core`. The workspace's manifest patches `luau0-src` with
    /// `../engine`'s, outside that workspace, as a game's own names the engine's patch of Luau.
    fn workspace(root: &Path) {
        let manifest = |name: &str, more: &str| {
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{more}")
        };
        let engine = root.parent().unwrap().join("engine");
        let _ = fs::remove_dir_all(&engine);
        for (path, text) in [
            ("Cargo.toml", ENGINE.to_owned()),
            ("Cargo.lock", "version = 4\n".to_owned()),
            ("README.md", "An engine.\n".to_owned()),
            (
                "front/Cargo.toml",
                manifest("front", "\n[dependencies]\ncore = { path = \"../core\" }\n"),
            ),
            ("front/src/lib.rs", "\n".to_owned()),
            ("core/Cargo.toml", manifest("core", "")),
            ("core/src/lib.rs", "\n".to_owned()),
            ("vendor/luau0-src/Cargo.toml", manifest("luau0-src", "")),
            ("vendor/luau0-src/.gitignore", "Cargo.lock\n".to_owned()),
            ("vendor/luau0-src/src/lib.rs", "\n".to_owned()),
            (
                "vendor/luau0-src/luau/VM/src/ggcharge.h",
                "#define GG_CODE_INTERRUPTS 3\n".to_owned(),
            ),
        ] {
            let path = engine.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"game\", \"lib\", \"tested\"]\nresolver = \"3\"\n\n\
                 [patch.crates-io]\nluau0-src = { path = \"../engine/vendor/luau0-src\" }\n"
                    .to_owned(),
            ),
            ("Cargo.lock", "version = 4\n".to_owned()),
            ("README.md", "A workspace.\n".to_owned()),
            (
                "game/Cargo.toml",
                manifest(
                    "game",
                    "\n[dependencies]\nlib = { path = \"../lib\" }\nfront = { path = \"../../engine/front\" }\n\n[dev-dependencies]\ntested = { path = \"../tested\" }\n",
                ),
            ),
            ("game/build.rs", "fn main() {}\n".to_owned()),
            ("game/src/main.rs", "fn main() {}\n".to_owned()),
            ("game/assets/arena.ron", "()\n".to_owned()),
            ("lib/Cargo.toml", manifest("lib", "")),
            ("lib/src/lib.rs", "pub const SPEED: f32 = 2.0;\n".to_owned()),
            ("lib/src/deep/more.rs", "\n".to_owned()),
            ("tested/Cargo.toml", manifest("tested", "")),
            ("tested/src/lib.rs", "\n".to_owned()),
            ("target/debug/game", "built\n".to_owned()),
        ];
        let _ = fs::remove_dir_all(root);
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    fn given(root: &Path, features: &[&str]) -> Given {
        Given {
            cargo: env!("CARGO").into(),
            rustc: "rustc".into(),
            dir: root.join("game"),
            package: "game".to_owned(),
            features: features.iter().map(|&feature| feature.to_owned()).collect(),
            rustflags: String::new(),
        }
    }

    /// Two machines' shipping builds remap their own folders, and still name one build.
    #[test]
    fn the_digest_leaves_out_remapped_paths() {
        let flags = |flags: &[&str]| digested_flags(&flags.join("\x1f"));
        let ada = flags(&[
            "-Ctarget-cpu=native",
            "--remap-path-prefix=/Users/ada/.cargo=/cargo",
            "--remap-path-prefix",
            "/Users/ada/game=/src",
        ]);
        let bob = flags(&[
            "-Ctarget-cpu=native",
            "--remap-path-prefix=/home/bob/.cargo=/cargo",
        ]);
        assert_eq!(ada, "-Ctarget-cpu=native");
        assert_eq!(ada, bob);
        assert_eq!(flags(&[]), "");
        // Another flag that starts the same is kept.
        assert_eq!(flags(&["--remap-path-prefixes"]), "--remap-path-prefixes");
    }

    #[test]
    fn the_digest_reads_the_game_s_code_and_the_workspace_s_wherever_they_are() {
        let base = env::temp_dir().join(format!("gg-api-build-{}", std::process::id()));
        let (here, there) = (base.join("here"), base.join("elsewhere").join("deeper"));
        workspace(&here);
        workspace(&there);
        let digest = |root: &Path| source(&given(root, &["DEV"])).expect("digested").digest;
        let ours = source(&given(&here, &["DEV"])).expect("digested");
        assert_eq!(ours.digest, digest(&there), "where the workspaces are");
        let engine = base.join("engine");
        let mut watched: Vec<String> = (ours.watched.iter())
            .map(|path| match path.strip_prefix(&engine) {
                Ok(_) => format!("../engine/{}", relative(&engine, path).unwrap()),
                Err(_) => relative(&here, path).unwrap(),
            })
            .collect();
        watched.sort();
        let expected = [
            "../engine/Cargo.toml",
            "../engine/core/Cargo.toml",
            "../engine/core/src",
            "../engine/front/Cargo.toml",
            "../engine/front/src",
            "../engine/vendor/luau0-src",
            "../engine/vendor/luau0-src/Cargo.toml",
            "../engine/vendor/luau0-src/src",
            "Cargo.lock",
            "Cargo.toml",
            "game/Cargo.toml",
            "game/build.rs",
            "game/src",
            "lib/Cargo.toml",
            "lib/src",
        ];
        assert_eq!(watched, expected);

        // What the game isn't compiled from.
        for (path, text) in [
            ("README.md", "Another.\n"),
            ("game/assets/arena.ron", "(changed)\n"),
            ("tested/src/lib.rs", "pub fn changed() {}\n"),
            ("target/debug/game", "rebuilt\n"),
            ("lib/src/.DS_Store", "Finder's\n"),
            ("../engine/README.md", "Another.\n"),
            (
                "../engine/Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"core\"\nversion = \"0.1.0\"\n",
            ),
            // What builds of the patch on its own write.
            ("../engine/vendor/luau0-src/Cargo.lock", "version = 4\n"),
            ("../engine/vendor/luau0-src/target/debug/built", "built\n"),
            (
                "../engine/vendor/luau0-src/target/debug/build/luau/VM/src/lvm.h",
                "// copied\n",
            ),
            (
                "../engine/vendor/luau0-src/.gitignore",
                "Cargo.lock\ntarget\n",
            ),
            // What the patch's build doesn't read: its docs, and an editor's backups.
            ("../engine/vendor/luau0-src/README.md", "Edits.\n"),
            (
                "../engine/vendor/luau0-src/luau/VM/src/ggcharge.h~",
                "#define GG_CODE_INTERRUPTS 2\n",
            ),
            ("../engine/vendor/luau0-src/luau/VM/src/lvm.cpp.orig", "\n"),
        ] {
            let path = there.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            assert_eq!(ours.digest, digest(&there), "{}", path.display());
        }
        // What it is compiled from.
        let mut seen = vec![ours.digest];
        let inherited = format!("{ENGINE}\n[workspace.package]\nversion = \"0.1.0\"\n");
        for (path, text) in [
            ("lib/src/deep/more.rs", "pub fn more() {}\n"),
            (
                "Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"game\"\nversion = \"0.1.0\"\n",
            ),
            ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.99.1\"\n"),
            ("../engine/core/src/lib.rs", "pub const MORE: u8 = 1;\n"),
            ("../engine/Cargo.toml", &*inherited),
            // The patch's C++, outside its `src/`, which two engines alike but for it would
            // simulate scripts differently with, and its build script's code.
            (
                "../engine/vendor/luau0-src/luau/VM/src/ggcharge.h",
                "#define GG_CODE_INTERRUPTS 4\n",
            ),
            ("../engine/vendor/luau0-src/luau/VM/src/lvm.cpp", "\n"),
            (
                "../engine/vendor/luau0-src/src/lib.rs",
                "pub struct Build;\n",
            ),
        ] {
            fs::write(there.join(path), text).unwrap();
            let changed = digest(&there);
            assert!(!seen.contains(&changed), "{path}");
            seen.push(changed);
        }
        let featured = source(&given(&there, &["DEV", "TRACY"])).expect("digested");
        assert!(!seen.contains(&featured.digest), "features");
        fs::remove_dir_all(&base).unwrap();
    }

    /// The digest finds a workspace's patches by path in either form TOML writes a table, in its
    /// manifest and in its cargo config, and leaves those by git to `Cargo.lock`.
    #[test]
    fn the_digest_finds_the_patches_cargo_takes_from_the_workspace() {
        let root = env::temp_dir().join(format!("gg-api-patched-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".cargo")).unwrap();
        let manifest = "[workspace]\nmembers = []\n\n\
                        [patch.crates-io]\nluau0-src = { path = \"../engine/vendor/luau0-src\" }\n\
                        cc = { git = \"https://example.com/cc.git\", rev = \"1\" }\n\n\
                        [patch.crates-io.mlua]\npath = \"./forks/x/../mlua\"\n\n\
                        [patch.\"https://example.com/repo.git\"]\nfork = { path = \"fork\" }\n";
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        let config = "[patch.crates-io]\nlibm = { path = \"libm\" }\n";
        fs::write(root.join(".cargo/config.toml"), config).unwrap();
        let found = patched(&root).expect("read");
        let engine = root.parent().unwrap().join("engine");
        let expected = [
            engine.join("vendor").join("luau0-src"),
            root.join("forks").join("mlua"),
            root.join("fork"),
            root.join("libm"),
        ];
        assert_eq!(found, expected);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A PNG's signature and header, of `width` by `height` pixels: all an icon check reads.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend(width.to_be_bytes());
        png.extend(height.to_be_bytes());
        png.extend([8, 6, 0, 0, 0]);
        png
    }

    #[test]
    fn an_icon_is_a_png_of_256_by_256_pixels() {
        let path = Path::new("icon.png");
        assert_eq!(check_icon(path, &png(256, 256)), Ok(()));
        let mut not_png = png(256, 256);
        not_png[1] = b'J';
        for refused in [
            png(255, 256),
            png(256, 512),
            not_png,
            b"GIF89a".to_vec(),
            Vec::new(),
        ] {
            let code = check_icon(path, &refused).err().map(|failure| failure.code);
            assert_eq!(
                code.as_deref(),
                Some(codes::BUILD_ICON.as_str()),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn luau_builds_with_no_fused_multiply_add_from_luau_s_flags_and_none_after() {
        let linux = "x86_64-unknown-linux-gnu";
        let (off, fast) = ("-O2 -ffp-contract=off", "-ffp-contract=fast -g");
        let luau = ("LUAU_CXXFLAGS", off);
        let check = |target: &str, host: &str, vars: &[(&str, &str)]| {
            let var = |name: &str| {
                let set = vars.iter().find(|(set, _)| *set == name);
                set.map(|(_, value)| (*value).to_owned())
            };
            check_cxx_contract(target, host, var)
        };
        let failure = check(linux, linux, &[]).expect_err("no flags");
        assert_eq!(failure.code, codes::BUILD_FLAGS.as_str());
        let fix = "`LUAU_CXXFLAGS = \"-ffp-contract=off\"`";
        assert!(failure.message.contains(fix), "{}", failure.message);
        assert_eq!(check("aarch64-pc-windows-msvc", linux, &[]), Ok(()));

        let on_linux = |vars: &[(&str, &str)]| check(linux, linux, vars).is_ok();
        let (underscored, dashed) = (
            "CXXFLAGS_x86_64_unknown_linux_gnu",
            "CXXFLAGS_x86_64-unknown-linux-gnu",
        );
        assert!(on_linux(&[luau]));
        assert!(on_linux(&[luau, ("CXXFLAGS", "-O3 -march=native")]));
        // Luau doesn't build again when cc's variables change.
        assert!(!on_linux(&[(underscored, off)]));
        let undone = "-ffp-contract=off -ffp-contract=on";
        assert!(!on_linux(&[("LUAU_CXXFLAGS", undone)]));
        // cc's variables come after Luau's, and the last instance wins.
        for name in ["CXXFLAGS", "HOST_CXXFLAGS", underscored, dashed] {
            assert!(!on_linux(&[luau, (name, fast)]), "{name}");
        }
        assert!(on_linux(&[luau, ("CXXFLAGS", fast), (dashed, off)]));
        assert!(!on_linux(&[luau, ("CXXFLAGS", off), (dashed, fast)]));
        // `TARGET_CXXFLAGS` applies to a target other than the host, `HOST_CXXFLAGS` to the host.
        assert!(on_linux(&[luau, ("TARGET_CXXFLAGS", fast)]));
        let mac = "aarch64-apple-darwin";
        assert!(check(mac, linux, &[luau, ("TARGET_CXXFLAGS", fast)]).is_err());
        assert!(check(mac, linux, &[luau, ("HOST_CXXFLAGS", fast)]).is_ok());
        let dotted = "thumbv8m.main-none-eabi";
        let its = "CXXFLAGS_thumbv8m_main_none_eabi";
        assert!(check(dotted, dotted, &[luau, (its, fast)]).is_err());
    }

    /// A build of crates.io's luau0-src fails, giving the patch line that names the engine's.
    #[test]
    fn luau_without_the_engine_s_patch_is_refused_with_the_line_to_add() {
        let engine = Path::new("/work/engine/crates/gg-engine");
        assert_eq!(check_luau_patched(true, engine), Ok(()));
        let failure = check_luau_patched(false, engine).expect_err("unpatched");
        assert_eq!(failure.code, codes::BUILD_UNPATCHED.as_str());
        let line = "luau0-src = { path = \"/work/engine/crates/gg-engine/vendor/luau0-src\" }";
        for part in ["`[patch.crates-io]`", line] {
            assert!(failure.message.contains(part), "{}", failure.message);
        }
    }
}
