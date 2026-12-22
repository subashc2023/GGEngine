//! Cargo, for `gg`.
//!
//! - Building a package.
//! - The target directory, where games write session files.
//! - What `gg run` and `gg ship` need of a package.
//! - Whether a project's game is the package beside its manifest.
//!
//! Each runs cargo in a given directory, else in `gg`'s own.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

use gg_api::Failure;
use serde_json::Value;

use crate::codes;
use crate::{Scope, dx};

/// Cargo ([`cargo_program`]), run in `dir`, else in `gg`'s own directory.
pub(crate) fn cargo(dir: Option<&Path>) -> Command {
    let mut command = Command::new(cargo_program());
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command
}

/// The cargo running `gg` (`cargo gg`), else the first on `PATH`.
pub(crate) fn cargo_program() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

/// What a build made: its executable, and `GG_SOURCE` if its build script gives one (gg-api's
/// `build`).
pub(crate) struct Built {
    pub(crate) exe: PathBuf,
    pub(crate) source: Option<String>,
}

/// The binary Cargo would run. Cargo names packages on the command line and uses IDs in messages.
#[derive(Clone)]
pub(crate) struct Binary {
    pub(crate) package: String,
    pub(crate) name: String,
    id: String,
}

impl Binary {
    pub(crate) fn selection(&self) -> [&str; 4] {
        ["--package", &self.package, "--bin", &self.name]
    }

    /// The executable only if this artifact belongs to the selected game.
    pub(crate) fn artifact(&self, message: &Value) -> Option<PathBuf> {
        let target = &message["target"];
        if message["package_id"] == self.id
            && target["name"] == self.name
            && target["kind"][0] == "bin"
            && message["profile"]["test"] != true
        {
            return message["executable"].as_str().map(PathBuf::from);
        }
        None
    }

    /// An ambiguous result must never launch or ship a game.
    pub(crate) fn executable(&self, mut paths: Vec<PathBuf>) -> Result<PathBuf, String> {
        if paths.len() != 1 {
            return Err(format!(
                "cargo reported {} executables for --package {} --bin {}, expected one",
                paths.len(),
                self.package,
                self.name
            ));
        }
        Ok(paths.pop().expect("one executable"))
    }

    #[cfg(test)]
    pub(crate) fn fixture(name: &str) -> Self {
        Self {
            package: name.into(),
            name: name.into(),
            id: name.into(),
        }
    }
}

/// Forces Cargo to rebuild a package's binaries and library, or just one binary.
///
/// A plain rebuild must notice edits that preserved timestamps. A patchable build must record
/// the selected binary's compiler and linker arguments even when nothing changed. Scanning
/// `deps` for the binary would also find its tests and walk every incremental object on macOS.
pub(crate) fn invalidate(
    profile: &Path,
    package: &str,
    only_bin: Option<&str>,
) -> Result<(), String> {
    // The pinned Cargo keeps markers in .fingerprint/PACKAGE-HASH. Standalone games can
    // use a Cargo that keeps them under build/PACKAGE/HASH/fingerprint.
    let prefix = format!("{package}-");
    let layouts = [
        (profile.join(".fingerprint"), prefix.as_str()),
        (profile.join("build").join(package), ""),
    ];
    for (root, prefix) in layouts {
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let Some(hash) = name.to_str().and_then(|name| name.strip_prefix(prefix)) else {
                continue;
            };
            if hash.len() != 16
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let mut markers = entry.path();
            if prefix.is_empty() {
                markers.push("fingerprint");
            }
            for file in fs::read_dir(markers).into_iter().flatten().flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                let selected = match only_bin {
                    Some(bin) => name.strip_prefix("bin-") == Some(bin),
                    None => name.starts_with("bin-") || name.starts_with("lib-"),
                };
                if selected && !name.contains('.') {
                    crate::run::remove(&file.path()).map_err(|error| {
                        format!("can't refresh {}: {error}", file.path().display())
                    })?;
                }
            }
        }
    }
    Ok(())
}

/// Builds `binary` in `dir` with `args` (`--release`...), showing rustc's messages on stderr.
///
/// # Errors
///
/// - `gg.build`: cargo can't run, the build fails or there's no unique executable.
pub(crate) fn build(binary: &Binary, args: &[&str], dir: Option<&Path>) -> Result<Built, Failure> {
    build_with(binary, args, &[], dir)
}

/// [`build`], with `envs` set in cargo's environment.
pub(crate) fn build_with(
    binary: &Binary,
    args: &[&str],
    envs: &[(&str, &str)],
    dir: Option<&Path>,
) -> Result<Built, Failure> {
    let mut command = cargo(dir);
    command.arg("build").args(binary.selection()).args(args);
    command.envs(envs.iter().copied());
    let format = if io::stderr().is_terminal() {
        "--message-format=json-diagnostic-rendered-ansi"
    } else {
        "--message-format=json"
    };
    command.arg(format);
    let failed = |what: String| Failure::new(codes::GG_BUILD, what);
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let messages = BufReader::new(child.stdout.take().expect("piped"));
    let said = read_messages(
        Some(binary),
        messages.lines().map_while(Result::ok),
        |rendered| {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a closed stderr leaves nowhere to report to"
            )]
            let _ = io::stderr().lock().write_all(rendered.as_bytes());
        },
    );
    let status = child
        .wait()
        .map_err(|error| failed(format!("cargo didn't finish: {error}")))?;
    if !status.success() {
        let args = args.iter().map(|arg| format!(" {arg}")).collect::<String>();
        let what = format!("cargo build {}{args}", binary.selection().join(" "));
        return Err(failed(if said.errors.is_empty() {
            format!("`{what}` failed, as cargo said above")
        } else {
            format!("`{what}` failed:\n\n{}", listed_errors(&said.errors))
        }));
    }
    let exe = binary.executable(said.executables).map_err(failed)?;
    Ok(Built {
        exe,
        source: said.source,
    })
}

/// How many errors a failure gives. An early error often causes the rest, so the rest are counted.
const MOST_ERRORS: usize = 5;

/// The most bytes of each error a failure gives.
const MOST_ERROR: usize = 2_000;

/// Cuts `text` to `most` bytes at a character boundary, and says so. A note's message is bounded.
pub(crate) fn fit(text: &str, most: usize) -> String {
    const CUT: &str = "\n\n(cut short: `gg run`'s output holds the rest)";
    if text.len() <= most {
        return text.to_owned();
    }
    let end = text.floor_char_boundary(most.saturating_sub(CUT.len()));
    format!("{}{CUT}", &text[..end])
}

/// Whether plain `error` is rustc's summary (`error: aborting due to 2 previous errors`).
pub(crate) fn summary(error: &str) -> bool {
    error.starts_with("error: aborting due to")
}

/// The first [`MOST_ERRORS`] of `errors`, each [`fit`] to [`MOST_ERROR`], then a count of the
/// rest. `gg run` repeats this list with each call while no game answers.
pub(crate) fn listed_errors(errors: &[String]) -> String {
    let shown = errors
        .iter()
        .take(MOST_ERRORS)
        .map(|error| fit(error, MOST_ERROR));
    let mut listed = shown.collect::<Vec<_>>().join("\n\n");
    match errors.len().saturating_sub(MOST_ERRORS) {
        0 => {}
        1 => listed.push_str("\n\n(and 1 more error)"),
        more => listed.push_str(&format!("\n\n(and {more} more errors)")),
    }
    listed
}

/// What a build said.
///
/// - Executables of the selected target.
/// - `GG_SOURCE`, whether or not cargo ran the build script.
/// - rustc's errors, plain, each once.
#[derive(Debug, Default, PartialEq)]
struct Said {
    executables: Vec<PathBuf>,
    source: Option<String>,
    errors: Vec<String>,
}

/// rustc's errors in cargo's JSON `lines`, plain, each once.
pub(crate) fn read_errors(lines: impl Iterator<Item = String>) -> Vec<String> {
    read_messages(None, lines, |_| {}).errors
}

/// Reads cargo's JSON `lines`, giving `show` each rustc message as rendered.
fn read_messages(
    binary: Option<&Binary>,
    lines: impl Iterator<Item = String>,
    mut show: impl FnMut(&str),
) -> Said {
    let mut said = Said::default();
    for line in lines {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match message["reason"].as_str() {
            Some("compiler-artifact") => {
                if let Some(path) = binary.and_then(|bin| bin.artifact(&message)) {
                    said.executables.push(path);
                }
            }
            Some("build-script-executed")
                if binary.is_some_and(|bin| message["package_id"] == bin.id) =>
            {
                let source = (list(&message["env"]).iter())
                    .find(|pair| pair[0] == "GG_SOURCE")
                    .and_then(|pair| pair[1].as_str());
                if let Some(source) = source {
                    said.source = Some(source.to_owned());
                }
            }
            Some("compiler-message") => {
                let diagnostic = &message["message"];
                let Some(rendered) = diagnostic["rendered"].as_str() else {
                    continue;
                };
                show(rendered);
                let level = diagnostic["level"].as_str().unwrap_or_default();
                let error = dx::plain(rendered);
                if level.starts_with("error") && !summary(&error) && !said.errors.contains(&error) {
                    said.errors.push(error);
                }
            }
            _ => {}
        }
    }
    said
}

/// The directory cargo builds the workspace into, as cargo would find it from `dir`.
///
/// It is found once per process for each directory, by [`target_in`]. Where gg can't be sure,
/// `cargo metadata` says. `cargo metadata` takes ~24 ms on an M3 Pro, while `gg status` with no
/// game takes 5.
///
/// # Errors
///
/// - `gg.cargo`: cargo can't say, for example outside a workspace.
pub(crate) fn target_dir(dir: Option<&Path>) -> Result<PathBuf, Failure> {
    static FOUND: Mutex<BTreeMap<PathBuf, PathBuf>> = Mutex::new(BTreeMap::new());
    let found = || FOUND.lock().unwrap_or_else(PoisonError::into_inner);
    let here = std::env::current_dir().unwrap_or_default();
    let asked = match dir {
        Some(dir) => here.join(dir),
        None => here,
    };
    if let Some(target) = found().get(&asked) {
        return Ok(target.clone());
    }
    let target = match target_in(&asked, &|name| std::env::var_os(name)) {
        Some(target) => target,
        None => target_of(&metadata(false, dir)?)?,
    };
    found().insert(asked, target.clone());
    Ok(target)
}

/// Where cargo run in `dir` builds, decided the way cargo decides it.
///
/// `dir` is a full path, and `var` reads the environment. The first of these that's set wins:
/// - `CARGO_TARGET_DIR`.
/// - `CARGO_BUILD_TARGET_DIR`.
/// - The `build.target-dir` of the nearest config from `dir` up, then of cargo's home's config.
/// - `target` in the workspace's root ([`root`]).
///
/// Returns `None` where gg can't be sure: a config or manifest that doesn't read, both `config`
/// and `config.toml` in one place, a config that includes others, or no home.
fn target_in(dir: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    for name in ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        if let Some(target) = var(name).filter(|target| !target.is_empty()) {
            return Some(dir.join(target));
        }
    }
    let home = match var("CARGO_HOME") {
        Some(home) => dir.join(home),
        None => PathBuf::from(var("HOME").or_else(|| var("USERPROFILE"))?).join(".cargo"),
    };
    let configs = dir.ancestors().map(|dir| dir.join(".cargo"));
    for config in configs.chain([home.clone()]) {
        if let Some(target) = configured(&config)? {
            return Some(target);
        }
    }
    root(dir, &home).map(|root| root.join("target"))
}

/// The `build.target-dir` that the config in `dir` sets, resolved from the directory holding `dir`.
///
/// `dir` is a `.cargo` directory. Returns `Some(None)` where the config sets none or there's no
/// config, and `None` where gg can't be sure.
fn configured(dir: &Path) -> Option<Option<PathBuf>> {
    let text = match (read(&dir.join("config.toml"))?, read(&dir.join("config"))?) {
        (Some(_), Some(_)) => return None,
        (Some(text), None) | (None, Some(text)) => text,
        (None, None) => return Some(None),
    };
    let config: toml_edit::DocumentMut = text.parse().ok()?;
    if config.contains_key("include") {
        return None;
    }
    let target = config
        .get("build")
        .and_then(|build| build.get("target-dir"));
    match target {
        Some(target) => Some(Some(dir.parent()?.join(target.as_str()?))),
        None => Some(None),
    }
}

/// The value of the environment variable `name` that cargo run in `dir` gives build scripts,
/// decided the way cargo decides it.
///
/// `dir` is a full path, and `var` reads the environment. The nearest config from `dir` up that
/// sets `name` under `[env]`, then cargo's home's, gives the config's value. It counts where the
/// environment lacks `name`, or where the config forces it (`force = true`). Returns the value,
/// and whether a config forced it. `Some(None)` where neither sets it, and `None` where gg can't
/// be sure, as [`target_in`] says.
pub(crate) fn env_in(
    dir: &Path,
    name: &str,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Option<Option<(String, bool)>> {
    let home = match var("CARGO_HOME") {
        Some(home) => dir.join(home),
        None => PathBuf::from(var("HOME").or_else(|| var("USERPROFILE"))?).join(".cargo"),
    };
    let set = match var(name) {
        Some(value) => Some(value.into_string().ok()?),
        None => None,
    };
    let configs = dir.ancestors().map(|dir| dir.join(".cargo"));
    for config in configs.chain([home]) {
        if let Some((value, force)) = configured_env(&config, name)? {
            let set = set.filter(|_| !force).map(|set| (set, false));
            return Some(set.or(Some((value, force))));
        }
    }
    Some(set.map(|set| (set, false)))
}

/// The `[env]` value the config in `dir`, a `.cargo` directory, gives `name`, and whether it
/// forces it. `Some(None)` where the config sets none or there's no config, `None` where gg can't
/// be sure.
fn configured_env(dir: &Path, name: &str) -> Option<Option<(String, bool)>> {
    let text = match (read(&dir.join("config.toml"))?, read(&dir.join("config"))?) {
        (Some(_), Some(_)) => return None,
        (Some(text), None) | (None, Some(text)) => text,
        (None, None) => return Some(None),
    };
    let config: toml_edit::DocumentMut = text.parse().ok()?;
    if config.contains_key("include") {
        return None;
    }
    let Some(set) = config.get("env").and_then(|env| env.get(name)) else {
        return Some(None);
    };
    if let Some(value) = set.as_str() {
        return Some(Some((value.to_owned(), false)));
    }
    let value = set.get("value")?.as_str()?.to_owned();
    let force = match set.get("force") {
        Some(force) => force.as_bool()?,
        None => false,
    };
    Some(Some((value, force)))
}

/// The workspace's root, found from `dir` the way cargo's `find_root` finds it.
///
/// - The nearest manifest's directory, if it's a workspace's root.
/// - Else the root that manifest names (`package.workspace`).
/// - Else the nearest directory above whose workspace doesn't exclude the package, short of cargo's
///   `home`.
/// - Else the package's own directory.
///
/// Returns `None` where a manifest doesn't read, or where the package is under `home`, for example
/// a registry's package.
fn root(dir: &Path, home: &Path) -> Option<PathBuf> {
    let mut nearest = None;
    for dir in dir.ancestors() {
        if let Some(text) = read(&dir.join("Cargo.toml"))? {
            nearest = Some((dir, text));
            break;
        }
    }
    let (package, text) = nearest?;
    let manifest: toml_edit::DocumentMut = text.parse().ok()?;
    if manifest.contains_key("workspace") {
        return Some(package.to_owned());
    }
    if let Some(root) = manifest
        .get("package")
        .and_then(|package| package.get("workspace"))
    {
        return Some(package.join(root.as_str()?));
    }
    if package.starts_with(home) {
        return None;
    }
    for dir in package.ancestors().skip(1).take_while(|dir| *dir != home) {
        let Some(text) = read(&dir.join("Cargo.toml"))? else {
            continue;
        };
        let manifest: toml_edit::DocumentMut = text.parse().ok()?;
        if let Some(workspace) = manifest.get("workspace")
            && !excluded(workspace, dir, package)?
        {
            return Some(dir.to_owned());
        }
    }
    Some(package.to_owned())
}

/// Whether `workspace` excludes the package in `package`, the way cargo's `is_excluded` decides.
///
/// `workspace` is the table of the manifest in `root`. The package is excluded if it's under a path
/// of the table's `exclude`, and under none of its `members` as written.
fn excluded(workspace: &toml_edit::Item, root: &Path, package: &Path) -> Option<bool> {
    let under = |key: &str| -> Option<bool> {
        let Some(paths) = workspace.get(key) else {
            return Some(false);
        };
        let mut under = false;
        for path in paths.as_array()? {
            under |= package.starts_with(root.join(path.as_str()?));
        }
        Some(under)
    };
    Some(under("exclude")? && !under("members")?)
}

/// The text of the file at `path`: `Some(None)` if there's none, `None` if it doesn't read.
fn read(path: &Path) -> Option<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Some(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

/// `cargo metadata` in `dir`: the workspace and, with `deps`, its dependencies and their
/// resolution.
///
/// # Errors
///
/// - `gg.cargo`: cargo can't say, for example outside a workspace.
pub(crate) fn metadata(deps: bool, dir: Option<&Path>) -> Result<Value, Failure> {
    metadata_in(deps, false, dir)
}

fn metadata_in(deps: bool, locked: bool, dir: Option<&Path>) -> Result<Value, Failure> {
    let failed = |what: String| Failure::new(codes::GG_CARGO, what);
    let mut command = cargo(dir);
    command.args(["metadata", "--format-version", "1"]);
    if !deps {
        command.arg("--no-deps");
    }
    if locked {
        command.arg("--locked");
    }
    let output = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    if !output.status.success() {
        let message = "`cargo metadata` failed, as cargo said above; gg runs in a workspace";
        return Err(failed(message.to_owned()));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| failed(format!("`cargo metadata` gave what isn't JSON: {error}")))
}

/// # Errors
///
/// - `gg.cargo`: `metadata` names no target directory.
fn target_of(metadata: &Value) -> Result<PathBuf, Failure> {
    let target = metadata["target_directory"].as_str().ok_or_else(|| {
        Failure::new(
            codes::GG_CARGO,
            "`cargo metadata` named no target directory",
        )
    })?;
    Ok(PathBuf::from(target))
}

/// A package of the workspace, as `gg run`'s patches and `gg ship` need it.
pub(crate) struct Package {
    pub(crate) binary: Binary,
    pub(crate) manifest: PathBuf,
    /// The manifest's version: `0.1.0`.
    pub(crate) version: String,
    /// Whether the manifest names a license or a license file, which a shipped game's notices
    /// list.
    pub(crate) licensed: bool,
    /// The directory of the binary's root module: `apps/sandbox/src`.
    pub(crate) modules: PathBuf,
    pub(crate) build_script: Option<PathBuf>,
    /// Whether it has a library beside its binary.
    pub(crate) library: bool,
    /// The directories of the path packages its binary depends on, except through dev
    /// dependencies: the workspace's, and an engine by path outside it.
    pub(crate) deps: Vec<PathBuf>,
    /// The name and directory of each workspace package among those, and itself, that has a build
    /// script.
    pub(crate) scripts: Vec<(String, PathBuf)>,
    /// The release of subsecond its binary depends on, if any.
    pub(crate) subsecond: Option<String>,
    /// The engine checkout its binary builds with.
    ///
    /// It is two directories above gg-engine's manifest, because the engine's crates are in
    /// `crates/`. So it is the engine's workspace root, or a checkout outside it: one by path, or
    /// cargo's checkout of a git revision.
    pub(crate) engine: Option<PathBuf>,
    /// The workspace's root directory, and the directory cargo builds it into.
    pub(crate) root: PathBuf,
    pub(crate) target: PathBuf,
}

/// Package `name` of the workspace.
///
/// # Errors
///
/// - `gg.cargo`: cargo can't say.
/// - See [`package_in`].
pub(crate) fn package(name: &str, dir: Option<&Path>) -> Result<Package, Failure> {
    package_in(&metadata(true, dir)?, name)
}

/// [`package`], refusing to update `Cargo.lock`.
pub(crate) fn package_locked(name: &str, dir: Option<&Path>) -> Result<Package, Failure> {
    package_in(&metadata_in(true, true, dir)?, name)
}

/// Checks that `scope`'s game is the package beside the project's manifest. A copied manifest
/// fails the check.
///
/// # Errors
///
/// - `gg.project`: the game isn't that package. The message names both.
/// - `gg.cargo`: cargo can't say.
pub(crate) fn check_project(scope: &Scope) -> Result<(), Failure> {
    beside(&metadata(false, Some(scope.dir()))?, scope)
}

/// [`check_project`] on `metadata`. It compares canonical directories, because the project's
/// directory may be named in another form.
fn beside(metadata: &Value, scope: &Scope) -> Result<(), Failure> {
    let canonical = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let game = scope.game.as_str();
    let manifest = (list(&metadata["packages"]).iter())
        .find(|package| package["name"] == game)
        .and_then(|package| Some(PathBuf::from(package["manifest_path"].as_str()?)));
    let dir = manifest.as_deref().and_then(Path::parent).map(canonical);
    if dir == Some(canonical(scope.dir())) {
        return Ok(());
    }
    let found = match &manifest {
        Some(manifest) => format!(
            "that package's manifest is {}, not beside the project's",
            manifest.display()
        ),
        None => "the workspace has no such package".to_owned(),
    };
    let project = scope.manifest.display();
    let message = format!("the project {project} names its game `{game}`, but {found}");
    Err(Failure::new(codes::GG_PROJECT, message))
}

/// Package `name` of `metadata`. `metadata` has the dependencies.
///
/// # Errors
///
/// - `gg.build`: the workspace lacks it, or it has no binary `cargo run` would pick (the only one,
///   or its `default-run`).
/// - `gg.cargo`: `metadata` names no target directory.
fn package_in(metadata: &Value, name: &str) -> Result<Package, Failure> {
    let failed = |what: String| Failure::new(codes::GG_BUILD, what);
    let path = |value: &Value| PathBuf::from(value.as_str().unwrap_or_default());
    let dir = |package: &Value| {
        let manifest = path(&package["manifest_path"]);
        manifest.parent().map(Path::to_owned).unwrap_or_default()
    };
    let members: HashSet<&str> = (list(&metadata["workspace_members"]).iter())
        .filter_map(Value::as_str)
        .collect();
    let member = |package: &Value| {
        package["id"]
            .as_str()
            .is_some_and(|id| members.contains(id))
    };
    let packages: HashMap<&str, &Value> = (list(&metadata["packages"]).iter())
        .filter_map(|package| Some((package["id"].as_str()?, package)))
        .collect();
    let package = (list(&metadata["packages"]).iter())
        .find(|package| package["name"] == name && member(package))
        .ok_or_else(|| failed(format!("there's no package `{name}` in the workspace")))?;
    let targets = list(&package["targets"]);
    let is = |target: &&Value, kind: &str| list(&target["kind"]).iter().any(|of| of == kind);
    let bins: Vec<&Value> = targets.iter().filter(|target| is(target, "bin")).collect();
    let bin = match package["default_run"].as_str() {
        Some(run) => bins.into_iter().find(|bin| bin["name"] == run),
        None if bins.len() == 1 => bins.first().copied(),
        None => None,
    };
    let bin = bin.ok_or_else(|| {
        failed(format!(
            "package `{name}` has no binary, or more than one and no `default-run` to pick one"
        ))
    })?;
    let build_script = targets.iter().find(|target| is(target, "custom-build"));
    let libraries = ["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"];
    let library = (targets.iter()).any(|target| libraries.iter().any(|kind| is(&target, kind)));
    // What its binary builds with: all it reaches, except through dev dependencies.
    let nodes: HashMap<&str, &Value> = (list(&metadata["resolve"]["nodes"]).iter())
        .filter_map(|node| Some((node["id"].as_str()?, node)))
        .collect();
    let id = package["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| failed(format!("cargo gave no package ID for `{name}`")))?;
    let binary = bin["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| failed(format!("cargo gave no binary name for `{name}`")))?;
    let (mut reached, mut reaching) = (HashSet::new(), vec![id]);
    while let Some(id) = reaching.pop() {
        if !reached.insert(id) {
            continue;
        }
        let deps = nodes
            .get(id)
            .map(|node| list(&node["deps"]))
            .unwrap_or_default();
        for dep in deps {
            let built = match dep["dep_kinds"].as_array() {
                Some(kinds) => kinds.iter().any(|of| of["kind"] != "dev"),
                None => true,
            };
            if built && let Some(pkg) = dep["pkg"].as_str() {
                reaching.push(pkg);
            }
        }
    }
    let reached: Vec<&Value> = (reached.into_iter())
        .filter_map(|id| packages.get(id).copied())
        .collect();
    // Path packages, whose `source` is null: the workspace's members, and an engine by path.
    let mut deps: Vec<PathBuf> = (reached.iter())
        .filter(|dep| dep["source"].is_null() && dep["id"] != id)
        .map(|dep| dir(dep))
        .collect();
    deps.sort();
    let has_script = |package: &Value| {
        (list(&package["targets"]).iter()).any(|target| is(&target, "custom-build"))
    };
    let mut scripts: Vec<(String, PathBuf)> = (reached.iter())
        .filter(|dep| member(dep) && has_script(dep))
        .map(|dep| {
            (
                dep["name"].as_str().unwrap_or_default().to_owned(),
                dir(dep),
            )
        })
        .collect();
    scripts.sort();
    let subsecond = (reached.iter())
        .find(|dep| dep["name"] == "subsecond")
        .and_then(|dep| dep["version"].as_str())
        .map(str::to_owned);
    let engine = (reached.iter())
        .find(|dep| dep["name"] == "gg-engine")
        .and_then(|engine| Some(dir(engine).parent()?.parent()?.to_owned()));
    let modules = path(&bin["src_path"]).parent().map(Path::to_owned);
    Ok(Package {
        binary: Binary {
            package: name.to_owned(),
            name: binary.to_owned(),
            id: id.to_owned(),
        },
        manifest: path(&package["manifest_path"]),
        version: package["version"].as_str().unwrap_or_default().to_owned(),
        licensed: package["license"].is_string() || package["license_file"].is_string(),
        modules: modules.unwrap_or_default(),
        build_script: build_script.map(|script| path(&script["src_path"])),
        library,
        deps,
        scripts,
        subsecond,
        engine,
        root: path(&metadata["workspace_root"]),
        target: target_of(metadata)?,
    })
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A build's messages give its executable, source and errors, each once and plain. Every
    /// rustc message is shown, warnings included.
    #[test]
    fn a_builds_messages_give_its_executable_source_and_errors() {
        let error = |text: &str| json!({"reason": "compiler-message", "message": {"level": "error", "rendered": text}});
        let binary = package_in(&workspace(), "game").expect("game").binary;
        let script = |env: Value| json!({"reason": "build-script-executed", "package_id": "game", "env": env});
        let lines = [
            script(json!([])),
            script(json!([["OTHER", "x"], ["GG_SOURCE", "5c7cd8abeeed5f44"]])),
            script(json!([["OTHER", "y"]])),
            json!({"reason": "compiler-message", "message": {"level": "warning", "rendered": "w"}}),
            error("\u{1b}[31merror[E0308]\u{1b}[0m: mismatched types\n"),
            error("\u{1b}[31merror[E0308]\u{1b}[0m: mismatched types\n"),
            error("error: aborting due to 1 previous error\n"),
            json!({"reason": "compiler-artifact", "package_id": "game",
                "target": {"kind": ["bin"], "name": "gg-game"}, "executable": "target/debug/gg-game"}),
            json!({"reason": "build-script-executed", "package_id": "engine",
                "env": [["GG_SOURCE", "wrong"]]}),
            json!({"reason": "build-finished", "success": false}),
        ];
        let mut shown = Vec::new();
        let lines = lines
            .iter()
            .map(Value::to_string)
            .chain(["not JSON".to_owned()]);
        let built = read_messages(Some(&binary), lines, |rendered| {
            shown.push(rendered.to_owned())
        });
        assert_eq!(
            built,
            Said {
                executables: vec![PathBuf::from("target/debug/gg-game")],
                source: Some("5c7cd8abeeed5f44".to_owned()),
                errors: vec!["error[E0308]: mismatched types".to_owned()],
            }
        );
        assert_eq!(shown.len(), 4);
    }

    /// Neither a sibling built last nor another package's identically named target can win.
    #[test]
    fn only_one_artifact_of_the_selected_binary_counts() {
        let mut metadata = workspace();
        metadata["packages"][4]["default_run"] = json!("first");
        metadata["packages"][4]["name"] = json!("game-package");
        let binary = package_in(&metadata, "game-package").expect("pair").binary;
        assert_eq!(
            binary.selection(),
            ["--package", "game-package", "--bin", "first"]
        );
        let artifact = |id: &str, name: &str, kind: &str| {
            json!({
                "reason": "compiler-artifact", "package_id": id, "target": {"name": name, "kind": [kind]},
                "executable": format!("{id}/{name}")
            })
        };
        let selected = artifact("pair", "first", "bin");
        let mut test = selected.clone();
        test["profile"] = json!({"test": true});
        let lines = [
            selected.clone(),
            artifact("pair", "second", "bin"),
            artifact("other", "first", "bin"),
            artifact("pair", "first", "example"),
            test,
        ];
        let pick = |lines: &[Value]| {
            let said = read_messages(Some(&binary), lines.iter().map(Value::to_string), |_| {});
            binary.executable(said.executables)
        };
        assert_eq!(pick(&lines), Ok(PathBuf::from("pair/first")));
        assert!(pick(&lines[1..]).is_err());
        assert!(pick(&[selected.clone(), selected]).is_err());
    }

    /// A failure gives the first errors, long ones cut, and counts the rest.
    #[test]
    fn a_builds_errors_are_bounded() {
        let errors: Vec<String> = (0..8).map(|at| format!("error {at}")).collect();
        let listed = listed_errors(&errors);
        assert!(listed.starts_with("error 0\n\nerror 1"), "{listed}");
        assert!(
            listed.contains("error 4") && !listed.contains("error 5"),
            "{listed}"
        );
        assert!(listed.ends_with("(and 3 more errors)"), "{listed}");
        assert_eq!(listed_errors(&errors[..1]), "error 0");
        let long = listed_errors(&["x".repeat(10_000)]);
        assert!(long.len() <= MOST_ERROR && long.ends_with("holds the rest)"));
    }

    /// The target directory is found the way cargo finds it: by the environment, then the nearest
    /// config, then the workspace's root. The root's members and exclusions count.
    #[test]
    fn the_target_directory_is_where_cargo_builds() {
        let root = std::env::temp_dir().join(format!("gg-target-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("made");
            fs::write(path, text).expect("written");
        };
        let home = root.join("home");
        let var = |name: &str| (name == "HOME").then(|| home.clone().into_os_string());
        let found = |dir: &str| target_in(&root.join(dir), &var);
        write(
            "w/Cargo.toml",
            "[workspace]\nmembers = [\"game\", \"tools/*\"]\nexclude = [\"apart\"]\n",
        );
        write("w/game/Cargo.toml", "[package]\nname = \"game\"\n");
        write("w/apart/Cargo.toml", "[package]\nname = \"apart\"\n");
        write(
            "w/pointed/Cargo.toml",
            "[package]\nname = \"pointed\"\nworkspace = \"../game\"\n",
        );
        assert_eq!(found("w"), Some(root.join("w/target")));
        assert_eq!(found("w/game/src"), Some(root.join("w/target")), "a member");
        assert_eq!(
            found("w/apart"),
            Some(root.join("w/apart/target")),
            "excluded"
        );
        assert_eq!(
            found("w/pointed"),
            Some(root.join("w/pointed/../game/target"))
        );
        // The nearest config's, resolved from the directory above its `.cargo`. Then the home's.
        let shared = root.join("shared");
        let config = format!("build.target-dir = '{}'\n", shared.display());
        write("home/.cargo/config.toml", &config);
        assert_eq!(found("w/game"), Some(shared), "a full path");
        write("w/.cargo/config.toml", "[build]\ntarget-dir = \"out\"\n");
        assert_eq!(found("w/game"), Some(root.join("w/out")));
        write("w/game/.cargo/config.toml", "[alias]\nx = \"run\"\n");
        assert_eq!(
            found("w/game"),
            Some(root.join("w/out")),
            "nearer, without one"
        );
        let env = |name: &str| match name {
            "CARGO_BUILD_TARGET_DIR" => Some(OsString::from("built")),
            name => var(name),
        };
        assert_eq!(target_in(&root.join("w"), &env), Some(root.join("w/built")));
        // Where gg can't be sure, cargo says.
        write("w/game/.cargo/config", "");
        assert_eq!(found("w/game"), None, "both names");
        write("w/apart/.cargo/config.toml", "include = \"more.toml\"\n");
        assert_eq!(found("w/apart"), None, "an include");
        assert_eq!(target_in(&root.join("w"), &|_| None), None, "no home");
        fs::remove_dir_all(&root).expect("removed");
    }

    /// A build script's variable comes from the environment, else the nearest config's `[env]`,
    /// then the home's. A config that forces its value wins over the environment.
    #[test]
    fn a_variable_is_what_cargo_gives_build_scripts() {
        let root = std::env::temp_dir().join(format!("gg-env-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("made");
            fs::write(path, text).expect("written");
        };
        let home = root.join("home");
        let var = |set: Option<&'static str>| {
            let home = home.clone();
            move |name: &str| match name {
                "HOME" => Some(home.clone().into_os_string()),
                "FLAGS" => set.map(OsString::from),
                _ => None,
            }
        };
        let found = |dir: &str, set| env_in(&root.join(dir), "FLAGS", &var(set));
        let some = |value: &str, forced| Some(Some((value.to_owned(), forced)));
        fs::create_dir_all(root.join("w/game")).expect("made");
        assert_eq!(found("w/game", None), Some(None), "none");
        assert_eq!(
            found("w/game", Some("-a")),
            some("-a", false),
            "the environment's"
        );
        write("home/.cargo/config.toml", "[env]\nFLAGS = \"-home\"\n");
        assert_eq!(found("w/game", None), some("-home", false), "the home's");
        write(
            "w/.cargo/config.toml",
            "[env]\nFLAGS = { value = \"-w\" }\n",
        );
        assert_eq!(found("w/game", None), some("-w", false), "the nearest");
        let first = some("-a", false);
        assert_eq!(
            found("w/game", Some("-a")),
            first,
            "the environment's first"
        );
        let forced = "[env]\nFLAGS = { value = \"-forced\", force = true }\n";
        write("w/game/.cargo/config.toml", forced);
        assert_eq!(found("w/game", Some("-a")), some("-forced", true), "forced");
        write("w/game/.cargo/config.toml", "include = \"more.toml\"\n");
        assert_eq!(found("w/game", None), None, "an include");
        fs::remove_dir_all(&root).expect("removed");
    }

    /// Where gg finds the workspace's target directory, cargo does too.
    #[test]
    fn the_target_directory_found_is_cargos() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        for dir in [
            here.join("../.."),
            here.join("src"),
            here.join("../../apps/sandbox"),
        ] {
            let found = target_in(&dir, &|name| std::env::var_os(name)).expect("found");
            let said = target_of(&metadata(false, Some(&dir)).expect("cargo said")).expect("said");
            let canonical = |path: &Path| fs::canonicalize(path).expect("there");
            assert_eq!(canonical(&found), canonical(&said), "{}", dir.display());
        }
    }

    /// A game whose binary depends on an engine (with a build script, macros and subsecond) and
    /// whose tests depend on a tool; and a game with two binaries and a library.
    fn workspace() -> Value {
        fn target(kind: &str, name: &str, src: &str) -> Value {
            json!({"kind": [kind], "name": name, "src_path": src})
        }
        let package = |id: &str, manifest: &str, targets: Value| {
            json!({"id": id, "name": id, "version": "0.1.0", "manifest_path": manifest,
                "default_run": null, "targets": targets})
        };
        let dep = |pkg: &str, kind: Value| json!({"pkg": pkg, "dep_kinds": [{"kind": kind}]});
        json!({
            "workspace_root": "/w",
            "target_directory": "/w/target",
            "workspace_members": ["game", "engine", "macros", "tool", "pair"],
            "packages": [
                package("game", "/w/game/Cargo.toml", json!([
                    target("bin", "gg-game", "/w/game/src/main.rs"),
                    target("custom-build", "build-script-build", "/w/game/build.rs"),
                ])),
                package("engine", "/w/engine/Cargo.toml", json!([
                    target("lib", "engine", "/w/engine/src/lib.rs"),
                    target("custom-build", "build-script-build", "/w/engine/build.rs"),
                ])),
                package("macros", "/w/macros/Cargo.toml", json!([
                    target("proc-macro", "macros", "/w/macros/src/lib.rs"),
                ])),
                package("tool", "/w/tool/Cargo.toml", json!([
                    target("lib", "tool", "/w/tool/src/lib.rs"),
                ])),
                package("pair", "/w/pair/Cargo.toml", json!([
                    target("bin", "first", "/w/pair/src/first.rs"),
                    target("bin", "second", "/w/pair/src/second.rs"),
                    target("lib", "pair", "/w/pair/src/lib.rs"),
                ])),
                {"id": "subsecond 0.7.2", "name": "subsecond", "version": "0.7.2",
                    "source": "registry+https://github.com/rust-lang/crates.io-index",
                    "manifest_path": "/r/subsecond/Cargo.toml", "targets": []},
            ],
            "resolve": {"nodes": [
                {"id": "game", "deps": [dep("engine", Value::Null), dep("tool", json!("dev"))]},
                {"id": "engine", "deps": [
                    dep("macros", json!("build")),
                    dep("subsecond 0.7.2", Value::Null),
                ]},
                {"id": "macros", "deps": []},
                {"id": "tool", "deps": []},
                {"id": "pair", "deps": []},
                {"id": "subsecond 0.7.2", "deps": []},
            ]},
        })
    }

    /// A project's game is the package beside its manifest, not a copied one's nor a missing one.
    #[test]
    fn a_projects_game_is_the_package_beside_it() {
        let scope = |game: &str| Scope {
            manifest: PathBuf::from("/w/game/project.ron"),
            game: game.to_owned(),
        };
        assert_eq!(beside(&workspace(), &scope("game")), Ok(()));
        for game in ["engine", "nothing"] {
            let refused = beside(&workspace(), &scope(game)).err();
            assert_eq!(
                refused.map(|failure| failure.code).as_deref(),
                Some(codes::GG_PROJECT.as_str())
            );
        }
    }

    #[test]
    fn a_package_is_its_binary_its_modules_and_the_workspace_packages_it_builds_with() {
        let game = package_in(&workspace(), "game").expect("the game");
        assert_eq!(game.binary.name, "gg-game");
        assert_eq!(game.manifest, Path::new("/w/game/Cargo.toml"));
        assert_eq!(game.version, "0.1.0");
        assert!(!game.licensed, "the fixture names no license");
        for field in ["license", "license_file"] {
            let mut licensed = workspace();
            licensed["packages"][0][field] = json!("MIT");
            let game = package_in(&licensed, "game").expect("the game");
            assert!(game.licensed, "{field}");
        }
        assert_eq!(game.modules, Path::new("/w/game/src"));
        assert_eq!(
            game.build_script.as_deref(),
            Some(Path::new("/w/game/build.rs"))
        );
        assert!(!game.library);
        // Not the tool its tests use, and not subsecond, which comes from a registry.
        let deps = [Path::new("/w/engine"), Path::new("/w/macros")];
        assert_eq!(game.deps, deps);
        let scripts = [
            ("engine".to_owned(), PathBuf::from("/w/engine")),
            ("game".to_owned(), PathBuf::from("/w/game")),
        ];
        assert_eq!(game.scripts, scripts);
        assert_eq!(game.subsecond.as_deref(), Some("0.7.2"));
        assert_eq!(game.root, Path::new("/w"));
        assert_eq!(game.target, Path::new("/w/target"));
        let engine = package_in(&workspace(), "engine")
            .err()
            .map(|error| error.code);
        assert_eq!(
            engine.as_deref(),
            Some(codes::GG_BUILD.as_str()),
            "no binary"
        );
        let pair = package_in(&workspace(), "pair")
            .err()
            .map(|error| error.code);
        assert_eq!(
            pair.as_deref(),
            Some(codes::GG_BUILD.as_str()),
            "no binary to pick"
        );
        let mut picked = workspace();
        picked["packages"][4]["default_run"] = json!("second");
        let pair = package_in(&picked, "pair").expect("the pair");
        assert_eq!(
            (pair.binary.name.as_str(), pair.subsecond),
            ("second", None)
        );
        assert!(pair.library);
        let none = package_in(&workspace(), "nothing")
            .err()
            .map(|error| error.code);
        assert_eq!(none.as_deref(), Some(codes::GG_BUILD.as_str()));
    }

    /// A game in a workspace of its own builds with the engine's crates by path, which a run
    /// watches like members. Crates from a registry or a git repository don't change.
    #[test]
    fn a_game_of_its_own_watches_the_engine_it_builds_with_by_path() {
        let package = |id: &str, manifest: &str, source: Value, targets: Value| {
            json!({"id": id, "name": id, "version": "0.1.0", "manifest_path": manifest,
                "source": source, "targets": targets})
        };
        let dep = |pkg: &str| json!({"pkg": pkg, "dep_kinds": [{"kind": null}]});
        let bin = json!([{"kind": ["bin"], "name": "gg-game", "src_path": "/g/src/main.rs"}]);
        let registry = json!("registry+https://github.com/rust-lang/crates.io-index");
        let git = json!("git+https://github.com/rust-windowing/winit?rev=48f0cd0#48f0cd0");
        let metadata = json!({
            "workspace_root": "/g",
            "target_directory": "/g/target",
            "workspace_members": ["game"],
            "packages": [
                package("game", "/g/Cargo.toml", Value::Null, bin),
                package("gg-engine", "/e/crates/gg-engine/Cargo.toml", Value::Null, json!([])),
                package("gg-core", "/e/crates/gg-core/Cargo.toml", Value::Null, json!([])),
                package("glam", "/r/glam/Cargo.toml", registry, json!([])),
                package("winit", "/c/git/checkouts/winit-1a2b/48f0cd0/Cargo.toml", git, json!([])),
            ],
            "resolve": {"nodes": [
                {"id": "game", "deps": [dep("gg-engine")]},
                {"id": "gg-engine", "deps": [dep("gg-core"), dep("glam"), dep("winit")]},
                {"id": "gg-core", "deps": []},
                {"id": "glam", "deps": []},
                {"id": "winit", "deps": []},
            ]},
        });
        let game = package_in(&metadata, "game").expect("the game");
        let deps = ["/e/crates/gg-core", "/e/crates/gg-engine"].map(PathBuf::from);
        assert_eq!(game.deps, deps);
    }

    /// A binary's engine is the gg-engine checkout it builds with, inside or outside the
    /// workspace, never one only its tests use.
    #[test]
    fn a_packages_engine_is_the_checkout_of_the_gg_engine_its_binary_builds_with() {
        // The game's metadata plus gg-engine at `manifest`, a `kind` dependency of node `node`.
        let engine = |manifest: &str, node: usize, kind: Value| {
            let mut metadata = workspace();
            let id = "gg-engine 0.1.0";
            let package = json!({"id": id, "name": "gg-engine", "version": "0.1.0",
                "manifest_path": manifest, "targets": []});
            (metadata["packages"].as_array_mut().expect("packages")).push(package);
            let dep = json!({"pkg": id, "dep_kinds": [{"kind": kind}]});
            let deps = metadata["resolve"]["nodes"][node]["deps"].as_array_mut();
            deps.expect("deps").push(dep);
            package_in(&metadata, "game").expect("the game").engine
        };
        let at = |dir: &str| Some(PathBuf::from(dir));
        let checkout = "/c/git/checkouts/ggengine-1a2b/48f0cd0";
        let outside = engine(
            &format!("{checkout}/crates/gg-engine/Cargo.toml"),
            1,
            Value::Null,
        );
        assert_eq!(outside, at(checkout));
        let inside = engine("/w/crates/gg-engine/Cargo.toml", 0, Value::Null);
        assert_eq!(inside, at("/w"));
        assert_eq!(
            engine("/e/crates/gg-engine/Cargo.toml", 0, json!("dev")),
            None
        );
        let game = package_in(&workspace(), "game").expect("the game");
        assert_eq!(game.engine, None);
    }

    /// Shipping's metadata lookup refuses a stale `Cargo.lock` without rewriting it.
    #[test]
    fn locked_package_lookup_refuses_a_stale_lockfile_without_updating_it() {
        let root = std::env::temp_dir().join(format!(
            "gg-build-locked-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("after epoch")
                .as_nanos()
        ));
        let src = root.join("src");
        fs::create_dir_all(&src).expect("temp crate");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"renamed\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("manifest");
        fs::write(src.join("main.rs"), "fn main() {}\n").expect("main");
        let stale = "version = 4\n\n[[package]]\nname = \"before\"\nversion = \"0.1.0\"\n";
        let lock = root.join("Cargo.lock");
        fs::write(&lock, stale).expect("stale lock");

        let err = match package_locked("renamed", Some(&root)) {
            Ok(_) => panic!("stale lockfile should fail --locked metadata"),
            Err(err) => err,
        };
        assert_eq!(err.code, codes::GG_CARGO);
        assert_eq!(fs::read_to_string(&lock).expect("lock still there"), stale);
        fs::remove_dir_all(&root).expect("cleaned");
    }
}
