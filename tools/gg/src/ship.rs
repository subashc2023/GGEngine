//! `gg ship`: the game built as it ships, in a folder named for the game.
//!
//! The folder is named by gg-api's `Project::name`. It holds the game with its cooked package and
//! the notices of what it's made from.
//! - On Windows and Linux, the GPU drivers install the Vulkan loader. The folder holds the
//!   executable and package side by side. On Windows it also holds the Visual C++ runtime.
//! - On macOS, the folder holds an app bundle, signed ad hoc. The bundle holds the Vulkan SDK's
//!   loader, KosmicKrisp (its Vulkan driver over Metal) and the icon.
//!
//! The symbols go under `ship-symbols`. They turn a panic's logged frames into lines
//! (ARCHITECTURE.md's Diagnostics).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gg_api::{Failure, Project};
use serde_json::{Value, json};

use crate::codes;
use crate::{Scope, build, run};

/// What `gg ship` ships: a package, a project's game, and the project gg works in, if any.
pub(crate) struct Ship {
    pub(crate) package: String,
    pub(crate) project: Option<Scope>,
}

/// Cargo's flags for a build as it ships. The `shipping` profile is in `.cargo/config.toml`.
///
/// - `--locked`, so the build takes `Cargo.lock` as it is.
/// - Each of `remaps`, a folder and the name it gets, as rustc's `--remap-path-prefix`, so the
///   executable and its symbols don't name the build machine's folders ([`remaps`]). A
///   `RUSTFLAGS` set in the environment takes their place, as cargo's config documents.
/// - With `forced`, Luau's C++ flags ([`luau_flags`]) as the `value` of the `LUAU_CXXFLAGS` that a
///   config forces. Cargo can't merge another form of value into that config's table. Unforced,
///   [`ship`] sets them in cargo's environment, which a config's `[env]` gives way to.
/// - On macOS rustc packs the debug info as it links, while the C and C++ objects the debug map
///   names still exist. A dsymutil run afterwards can't open those objects. Elsewhere the
///   profile's setting stands.
fn shipping(remaps: &[(PathBuf, &str)], forced: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = ["--no-default-features", "--profile", "shipping", "--locked"]
        .map(str::to_owned)
        .into();
    if !remaps.is_empty() {
        let flags: Vec<String> = (remaps.iter())
            .map(|(from, to)| {
                crate::new::toml_string(&format!("--remap-path-prefix={}={to}", from.display()))
            })
            .collect();
        args.push("--config".to_owned());
        args.push(format!("build.rustflags=[{}]", flags.join(",")));
    }
    if let Some(forced) = forced {
        args.push("--config".to_owned());
        let value = crate::new::toml_string(forced);
        args.push(format!("env.LUAU_CXXFLAGS.value={value}"));
    }
    if cfg!(target_os = "macos") {
        args.push("--config".to_owned());
        args.push("profile.shipping.split-debuginfo=\"packed\"".to_owned());
    }
    args
}

/// Luau's C++ flags for a build as it ships: `base`, the flags the build takes otherwise, then:
///
/// - `-DNDEBUG`, unless `base` has it, which turns Luau's asserts off. Luau asserts unless `NDEBUG`
///   is defined, and neither cc nor luau0-src defines it. The engine's `.cargo/config.toml` gives it
///   to every profile, but a game's own config may not.
/// - Except for MSVC (`msvc`), which has no such flag, `-ffile-prefix-map` for each of `remaps`,
///   so the asserts' and other `__FILE__`s name none of the build machine's folders. luau0-src
///   splits the flags at whitespace, so a folder with whitespace in its path is left out.
///
/// The flags go in `LUAU_CXXFLAGS`, the one variable whose change builds Luau again (gg-api's
/// `build::check_cxx_contract`). Shipping builds have a target directory of their own, so Luau
/// builds again there once, and development builds keep theirs.
fn luau_flags(base: &str, remaps: &[(PathBuf, &str)], msvc: bool) -> String {
    let mut flags: Vec<String> = base.split_whitespace().map(str::to_owned).collect();
    if !flags.iter().any(|flag| flag == "-DNDEBUG") {
        flags.push("-DNDEBUG".to_owned());
    }
    if !msvc {
        let maps = remaps.iter().filter_map(|(from, to)| {
            let from = from.to_str()?;
            let whole = !from.chars().any(char::is_whitespace);
            whole.then(|| format!("-ffile-prefix-map={from}={to}"))
        });
        flags.extend(maps);
    }
    flags.join(" ")
}

/// The folders a shipping build remaps, in the order rustc takes them: the last that matches a
/// path wins.
///
/// - Cargo's home, `/cargo`, which holds the registry's crates and git dependencies.
/// - The workspace's `root`, `/src`.
/// - The `engine`'s checkout, `/engine`, where it's outside the root.
///
/// `var` reads the environment. Cargo's home is `CARGO_HOME`, else `.cargo` in `HOME` or
/// `USERPROFILE`, and is left out where none is set.
fn remaps(
    root: &Path,
    engine: Option<&Path>,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<(PathBuf, &'static str)> {
    let home = match var("CARGO_HOME") {
        Some(home) => Some(root.join(home)),
        None => {
            (var("HOME").or_else(|| var("USERPROFILE"))).map(|home| Path::new(&home).join(".cargo"))
        }
    };
    let mut remaps: Vec<(PathBuf, &str)> = home.map(|home| (home, "/cargo")).into_iter().collect();
    remaps.push((root.to_owned(), "/src"));
    if let Some(engine) = engine.filter(|&engine| engine != root) {
        remaps.push((engine.to_owned(), "/engine"));
    }
    remaps
}

/// Checks that the package at `manifest` names a license, `licensed`, which its notices list.
///
/// Fails with `gg.ship`, naming the manifest and the fields that would do.
fn licensed(manifest: &Path, licensed: bool) -> Result<(), Failure> {
    if licensed {
        return Ok(());
    }
    let message = format!(
        "{} names no license, which the game's notices list: add `license = \"<SPDX \
         expression>\"` or `license-file` to its [package], or `license.workspace = true` in the \
         engine's workspace",
        manifest.display()
    );
    Err(Failure::new(codes::GG_SHIP, message))
}

/// Checks that `project`, in `dir`, doesn't ship under the identifier `gg new` gave it.
///
/// Fails with `gg.ship`, naming the manifest, for the placeholder. Two studios' games that kept it
/// could share a player's folders, and changing it later loses the players' saves.
fn identified(project: &Project, dir: &Path) -> Result<(), Failure> {
    let placeholder =
        |identifier: &&String| (identifier.to_ascii_lowercase()).starts_with(Project::PLACEHOLDER);
    let Some(identifier) = project.identifier.as_ref().filter(placeholder) else {
        return Ok(());
    };
    let game = identifier.split_at(Project::PLACEHOLDER.len()).1;
    let message = format!(
        "{}'s `identifier` is still `gg new`'s placeholder, `{identifier}`. It names the folders \
         of the players' saves, and changing it later loses them: make it your own, such as \
         `com.<studio>.{game}`",
        dir.join(Project::FILE).display()
    );
    Err(Failure::new(codes::GG_SHIP, message))
}

/// The cargo-about release that writes a shipped game's notices, as CI installs it.
pub(crate) const CARGO_ABOUT: &str = "0.9.2";

/// The loader's name in a bundle's `Contents/Frameworks`, and the name of the SDK's link to it.
/// gg-gpu loads the loader by this name.
const LOADER: &str = "libvulkan.1.dylib";

/// KosmicKrisp's library and manifest, by the Vulkan SDK's names.
const DRIVER: &str = "libvulkan_kosmickrisp.dylib";
const DRIVER_MANIFEST: &str = "libkosmickrisp_icd.json";

/// The oldest loader a bundle holds: SDK 1.4.370.0's. That SDK ships the Metal 4 KosmicKrisp with
/// the OOM kernel-panic fix and reworked barriers, and a loader that honors
/// `VK_LOADER_SEARCH_ONLY_IN_BUNDLE`.
const OLDEST_LOADER: [u32; 3] = [1, 4, 370];

/// The loader's and KosmicKrisp's licenses at SDK 1.4.370, with the copyright holders their
/// sources name. A later SDK's licenses need reading again.
const BUNDLED_NOTICES: [&str; 2] = [
    include_str!("../notices/vulkan-loader.txt"),
    include_str!("../notices/kosmickrisp.txt"),
];

/// The variable naming the certificate a Windows executable is signed with: its SHA-1 thumbprint,
/// in the user's or the machine's certificate store, as signtool's `/sha1` takes it.
const SIGN_CERT: &str = "GG_SIGN_CERT";

/// The variable naming the RFC 3161 timestamp server a Windows signature is timestamped by, so it
/// outlives the certificate. [`TIMESTAMP`] without it.
const SIGN_TIMESTAMP: &str = "GG_SIGN_TIMESTAMP";

/// The timestamp server without [`SIGN_TIMESTAMP`]: DigiCert's, which takes requests from anyone.
const TIMESTAMP: &str = "http://timestamp.digicert.com";

/// Cargo-about's template, embedded because an installed gg runs without its sources.
const LICENSES_TEMPLATE: &str = include_str!("../notices.hbs");

/// The Visual C++ runtime DLLs the executable imports, for Luau's and VMA's C++. Beside the
/// executable, they let it start without the Redistributable. Microsoft documents this local
/// deployment.
const RUNTIME: [&str; 3] = ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"];

/// The redist folder for the architecture gg runs on. gg builds the game.
const RUNTIME_ARCH: &str = if cfg!(target_arch = "aarch64") {
    "arm64"
} else {
    "x64"
};

/// Both folders are emptied on each ship. A package can itself be called `<game>-symbols`.
fn folders(target: &Path, package: &str) -> (PathBuf, PathBuf) {
    (
        target.join("ship").join(package),
        target
            .join("ship-symbols")
            .join(format!("{package}-symbols")),
    )
}

/// Builds and lays out `ship`'s package as it ships.
///
/// - Writes the [`licenses`] that its [`notices`] list. It's first, because it takes seconds and the
///   build takes minutes.
/// - Builds the package as it ships.
/// - Cooks its project into the package beside the executable, with the engine's [`cooker`]. A
///   build without `dev` finds the package there.
/// - Lays both out in `ship/<package>` of the target directory ([`files`]) with the [`notices`].
///   On Windows it adds the [`runtime`]. On macOS it adds the SDK's loader and KosmicKrisp (from
///   `VULKAN_SDK`) and the icon, [`sign`]ed.
/// - Lays the symbols out in `ship-symbols/<package>-symbols` ([`symbols`]).
/// - Prints a line of JSON naming each folder and each file in it, with its size.
///
/// A folder that fails is removed, so none looks shipped that isn't.
///
/// # Errors
///
/// - See [`run::check_game`].
/// - `project.read` or `project.bad`: the package's directory holds no project that reads.
/// - `gg.project`: the project names another game.
/// - `gg.cook`: the package doesn't build with gg-engine.
/// - Before building: `gg.ship` if the manifest names no license ([`licensed`]); `gg.notices` if
///   cargo-about can't run, and see [`licenses`]; on Windows, see [`redist`] and [`runtime`]; on
///   macOS, see [`sdk`]; `gg.ship` if the icon can't be read.
/// - `gg.build`: the package is missing, has no binary or doesn't build.
/// - `gg.cook`: its project doesn't cook.
/// - `gg.cargo`: cargo can't say what the workspace holds, as with a `Cargo.lock` that needs
///   updating.
/// - `gg.notices`: the credits can't be read; `gg.symbols` ([`pdb`], [`strip`], [`dsym`]);
///   `gg.ship`: a folder can't be laid out; see `sign`.
pub(crate) fn ship(ship: &Ship) -> Result<(), Failure> {
    let dir = ship.project.as_ref().map(Scope::dir);
    run::check_game(&ship.package, ship.project.as_ref())?;
    let package = build::package_locked(&ship.package, dir)?;
    let project_dir = package.manifest.parent().unwrap_or(Path::new("."));
    let project = Project::read(project_dir)?;
    if project.game != ship.package {
        let message = format!(
            "the project in {} names its game `{}`, not `{}`, beside whose manifest it is",
            project_dir.display(),
            project.game,
            ship.package
        );
        return Err(Failure::new(codes::GG_PROJECT, message));
    }
    let engine = package.engine.as_deref().ok_or_else(|| {
        let message = format!(
            "package `{}` doesn't build with gg-engine, whose cooker cooks a game's project",
            ship.package
        );
        Failure::new(codes::GG_COOK, message)
    })?;
    // Checked before the build, because the build takes minutes.
    licensed(&package.manifest, package.licensed)?;
    identified(&project, project_dir)?;
    about(&package.root)?;
    let bundle = if cfg!(target_os = "macos") {
        let sdk = sdk(std::env::var_os("VULKAN_SDK"))?;
        let icon = (project.icon_path(project_dir))
            .map(|path| {
                let png = fs::read(&path).map_err(|error| {
                    let message = format!("can't read the icon {}: {error}", path.display());
                    Failure::new(codes::GG_SHIP, message)
                })?;
                icns(&path, &png)
            })
            .transpose()?;
        Some(Bundle { sdk, icon })
    } else {
        None
    };
    let runtime = if cfg!(windows) {
        runtime(&redist(std::env::var_os("VCToolsRedistDir"))?, RUNTIME_ARCH)?
    } else {
        Vec::new()
    };
    let written = (package.target).join(format!("{}-licenses.txt", package.binary.name));
    let licenses = licenses(&package.root, &package.manifest, &written)?;
    let remaps = remaps(&package.root, Some(engine), &|name| std::env::var_os(name));
    let here = std::env::current_dir().unwrap_or_default();
    let cargo_dir = dir.map_or_else(|| here.clone(), |dir| here.join(dir));
    let base = build::env_in(&cargo_dir, "LUAU_CXXFLAGS", &|name| std::env::var_os(name));
    let msvc = cfg!(target_env = "msvc");
    let luau = base.map(|base| {
        let (base, forced) = base.unwrap_or_default();
        (luau_flags(&base, &remaps, msvc), forced)
    });
    if luau.is_none() {
        let message = "gg can't tell which `LUAU_CXXFLAGS` cargo gives this build, as a config \
                       includes another or doesn't read, so Luau's C++ builds as it does \
                       elsewhere: it asserts, and names the build machine's folders";
        crate::warn(codes::GG_LUAU_FLAGS, message, &cargo_dir);
    }
    let forced = (luau.as_ref()).and_then(|(flags, forced)| forced.then_some(flags.as_str()));
    let args = shipping(&remaps, forced);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let envs: Vec<(&str, &str)> = (luau.as_ref())
        .map(|(flags, _)| ("LUAU_CXXFLAGS", flags.as_str()))
        .into_iter()
        .collect();
    let built = build::build_with(&package.binary, &args, &envs, dir)?;
    let ggpk = built.exe.with_extension("ggpk");
    let cooker = cooker(engine, &package.root, &package.target, false);
    cook(project_dir, &ggpk, &cooker, dir)?;

    let name = project.name();
    let credits = project_dir.join("CREDITS.txt");
    let credits = match fs::read_to_string(&credits) {
        Ok(credits) => Some(credits),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            let message = format!("can't read {}: {error}", credits.display());
            return Err(Failure::new(codes::GG_NOTICES, message));
        }
    };
    let bundled = bundle.is_some();
    let notices = notices(
        &name,
        &package.version,
        credits.as_deref(),
        &licenses,
        bundled,
    );
    let kept = if cfg!(windows) {
        Kept::Pdb(pdb(&built.exe)?)
    } else if bundled {
        Kept::Dsym
    } else {
        Kept::Built
    };
    let exe = match kept {
        Kept::Built => strip(&built.exe)?,
        Kept::Pdb(_) | Kept::Dsym => built.exe.clone(),
    };
    let folder = Folder {
        identifier: bundle_identifier(&project),
        name: &name,
        version: &package.version,
        exe: &exe,
        ggpk: &ggpk,
        notices,
        runtime: &runtime,
        bundle: bundle.as_ref(),
    };
    let files = files(&folder);
    let build_txt = build_text(&project.game, &package.version, built.source.as_deref());
    let symbol_files = symbols(&name, &built.exe, &kept, build_txt);
    let (out, symbols_out) = folders(&package.target, &ship.package);
    let signing = if cfg!(windows) {
        Authenticode::of(&|name| std::env::var_os(name))
    } else {
        None
    };
    let shipped = lay_out(&out, &files).and_then(|laid| {
        if let Some(signing) = &signing {
            let exe = (files.iter()).find(|(path, _)| path.ends_with(".exe"));
            if let Some((path, _)) = exe {
                signing.sign(&at(&out, path))?;
            }
        }
        if bundled {
            let libraries: Vec<PathBuf> = (files.iter())
                .filter(|(path, _)| path.ends_with(".dylib"))
                .map(|(path, _)| at(&out, path))
                .collect();
            sign(&out.join(format!("{name}.app")), &libraries)?;
        }
        let mut symbols = lay_out(&symbols_out, &symbol_files)?;
        if let Kept::Dsym = kept {
            let at = format!("{name}.dSYM");
            dsym(&built.exe, &symbols_out.join(&at))?;
            symbols.push(json!({"path": at}));
        }
        Ok((laid, symbols))
    });
    if shipped.is_err() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the build's own error is returned, and a partial folder is replaced"
        )]
        let _ = fs::remove_dir_all(&out);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the build's own error is returned, and a partial folder is replaced"
        )]
        let _ = fs::remove_dir_all(&symbols_out);
    }
    let (laid, symbols) = shipped?;
    if cfg!(windows) && signing.is_none() {
        let message = format!(
            "the executable isn't signed, so Windows' SmartScreen warns each player who downloads \
             it, and some antivirus quarantines it: `{SIGN_CERT}` names a code-signing \
             certificate by its thumbprint"
        );
        crate::warn(codes::GG_UNSIGNED, &message, &out);
    }
    let symbols = json!({"dir": symbols_out, "files": symbols});
    crate::print(
        &json!({"shipped": ship.package, "dir": out, "files": laid, "symbols": symbols})
            .to_string(),
    );
    Ok(())
}

/// Cargo's arguments that run the cooker of the engine at `engine`, up to the cooker's own.
///
/// They name the cooker's `tools/cook` manifest. For an engine outside the game's workspace
/// `root`, they also name `target/gg-cook`, because the engine's own may sit in cargo's git
/// checkout. `optimized` builds it so, for a bake, whose time is its own code's: the first build
/// takes a minute or two more, and each bake a third of the time.
pub(crate) fn cooker(engine: &Path, root: &Path, target: &Path, optimized: bool) -> Vec<OsString> {
    let manifest = engine.join("tools").join("cook").join("Cargo.toml");
    let mut args: Vec<OsString> = vec!["run".into(), "--manifest-path".into(), manifest.into()];
    if optimized {
        args.push("--release".into());
    }
    if engine != root {
        args.extend(["--target-dir".into(), target.join("gg-cook").into()]);
    }
    args.push("--".into());
    args
}

/// Cooks `project` into the package at `ggpk`, running cargo in `dir` with [`cooker`]'s arguments.
/// Its output goes to stderr, keeping stdout for gg's line.
///
/// # Errors
///
/// - `gg.cook`: cargo can't run or the cooker fails.
fn cook(
    project: &Path,
    ggpk: &Path,
    cooker: &[OsString],
    dir: Option<&Path>,
) -> Result<(), Failure> {
    let failed = |what: String| Failure::new(codes::GG_COOK, what);
    let status = (build::cargo(dir).args(cooker))
        .args([project, ggpk])
        .stdout(io::stderr())
        .status()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    if !status.success() {
        let message = format!(
            "cooking {} into {} failed, as the cooker said above",
            project.display(),
            ggpk.display()
        );
        return Err(failed(message));
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
enum Content {
    Copy(PathBuf),
    Bytes(Vec<u8>),
}

struct Folder<'a> {
    /// The macOS bundle's ([`bundle_identifier`]).
    identifier: String,
    /// The game's `Project::name`. The files take that name.
    name: &'a str,
    version: &'a str,
    /// The executable players get, and its package.
    exe: &'a Path,
    ggpk: &'a Path,
    /// The text of NOTICES.txt.
    notices: String,
    /// On Windows.
    runtime: &'a [PathBuf],
    /// On macOS.
    bundle: Option<&'a Bundle>,
}

/// What a macOS bundle holds besides the game: the SDK's parts, and the `.icns` icon.
struct Bundle {
    sdk: Sdk,
    icon: Option<Vec<u8>>,
}

/// The files of `folder`, by `/`-separated path, named for the game.
///
/// The executable keeps its extension (`Shards.exe`). Without a bundle, all files sit side by side.
/// With one (macOS), they're laid out the way Apple lays out a bundle:
/// - the executable in `Contents/MacOS`;
/// - the package, being data, in `Contents/Resources` with the [`icns`];
/// - the loader and KosmicKrisp in `Contents/Frameworks`;
/// - the manifest in `Contents/Resources/vulkan/icd.d`, where a bundled loader looks;
/// - the [`info_plist`].
///
/// NOTICES.txt sits beside the bundle, outside its seal.
fn files(folder: &Folder) -> Vec<(String, Content)> {
    let name = folder.name;
    let extension = (folder.exe.extension())
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let (exe, ggpk) = (format!("{name}{extension}"), format!("{name}.ggpk"));
    let copy = |path: &Path| Content::Copy(path.to_owned());
    let notices = (
        "NOTICES.txt".to_owned(),
        Content::Bytes(folder.notices.clone().into_bytes()),
    );
    let Some(bundle) = folder.bundle else {
        let mut files = vec![(exe, copy(folder.exe)), (ggpk, copy(folder.ggpk))];
        for dll in folder.runtime {
            let file = dll.file_name().unwrap_or_default().to_string_lossy();
            files.push((file.into_owned(), copy(dll)));
        }
        files.push(notices);
        return files;
    };
    let contents = format!("{name}.app/Contents");
    let icon = bundle.icon.is_some();
    let plist = info_plist(&folder.identifier, name, folder.version, &exe, icon);
    let manifest = Content::Bytes(bundle.sdk.manifest.clone().into_bytes());
    let mut files = vec![
        (
            format!("{contents}/Info.plist"),
            Content::Bytes(plist.into_bytes()),
        ),
        (format!("{contents}/MacOS/{exe}"), copy(folder.exe)),
        (format!("{contents}/Resources/{ggpk}"), copy(folder.ggpk)),
        (
            format!("{contents}/Resources/vulkan/icd.d/{DRIVER_MANIFEST}"),
            manifest,
        ),
        (
            format!("{contents}/Frameworks/{LOADER}"),
            copy(&bundle.sdk.loader),
        ),
        (
            format!("{contents}/Frameworks/{DRIVER}"),
            copy(&bundle.sdk.driver),
        ),
    ];
    if let Some(icns) = &bundle.icon {
        files.push((
            format!("{contents}/Resources/{name}.icns"),
            Content::Bytes(icns.clone()),
        ));
    }
    files.push(notices);
    files
}

/// An icns of `png` at `path`, 256 by 256 pixels, as its one entry `ic08`.
///
/// File and entry each have a type and a big-endian length counting its 8-byte header.
///
/// # Errors
///
/// - `gg.ship`: `png` isn't a 256 by 256 PNG.
fn icns(path: &Path, png: &[u8]) -> Result<Vec<u8>, Failure> {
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
        Some([256, 256]) => {}
        Some([width, height]) => {
            let message = format!(
                "the icon {} is {width} by {height} pixels, not 256 by 256, as Windows and macOS \
                 take a game's icon",
                path.display()
            );
            return Err(Failure::new(codes::GG_SHIP, message));
        }
        None => {
            let message = format!("the icon {} isn't a PNG", path.display());
            return Err(Failure::new(codes::GG_SHIP, message));
        }
    }
    let len = u32::try_from(png.len()).ok();
    let entry = len.and_then(|len| len.checked_add(8));
    let total = entry.and_then(|entry| entry.checked_add(8));
    let (Some(entry), Some(total)) = (entry, total) else {
        let message = format!("the icon {} is too large for an icns", path.display());
        return Err(Failure::new(codes::GG_SHIP, message));
    };
    let mut icns = b"icns".to_vec();
    icns.extend(total.to_be_bytes());
    icns.extend(b"ic08");
    icns.extend(entry.to_be_bytes());
    icns.extend(png);
    Ok(icns)
}

/// The identifier of the bundle of `project`'s game: its own, else `com.ggengine.<game>`, with `-`
/// for `_`, because identifiers can't hold `_`.
fn bundle_identifier(project: &Project) -> String {
    let named = || format!("com.ggengine.{}", project.game.replace('_', "-"));
    project.identifier.clone().unwrap_or_else(named)
}

/// The Info.plist of the app bundle `identifier`, named `name`, with executable `exe`.
///
/// - The name is cut to the 15 characters macOS shows.
/// - The versions are `version`'s `MAJOR.MINOR.PATCH`.
/// - It needs macOS 26, for KosmicKrisp.
/// - `LSEnvironment` keeps the loader to the bundle's own driver. Launch Services sets it only for
///   Finder and `open` launches.
fn info_plist(identifier: &str, name: &str, version: &str, exe: &str, icon: bool) -> String {
    let escaped = |text: &str| {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let short: String = name.chars().take(15).collect();
    let short = escaped(&short);
    let identifier = escaped(identifier);
    let version = escaped(version.split(['-', '+']).next().unwrap_or(version));
    let exe = escaped(exe);
    let icon = if icon {
        format!(
            "\n    <key>CFBundleIconFile</key>\n    <string>{}.icns</string>",
            escaped(name)
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>{exe}</string>{icon}
    <key>CFBundleIdentifier</key>
    <string>{identifier}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{short}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.games</string>
    <key>LSEnvironment</key>
    <dict>
        <key>VK_LOADER_SEARCH_ONLY_IN_BUNDLE</key>
        <string>1</string>
    </dict>
    <key>LSMinimumSystemVersion</key>
    <string>26.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#
    )
}

/// What a macOS bundle holds of the Vulkan SDK.
#[derive(Debug, PartialEq)]
struct Sdk {
    /// The loader's file, held as [`LOADER`].
    loader: PathBuf,
    driver: PathBuf,
    /// KosmicKrisp's manifest, naming its library as the bundle holds it ([`bundled_manifest`]).
    manifest: String,
}

/// What a bundle holds of the SDK whose `macOS` folder is `dir` (`VULKAN_SDK`).
///
/// - The loader: the file `lib/libvulkan.1.dylib` links to. The file's name gives its release.
/// - KosmicKrisp's library, in `lib`.
/// - KosmicKrisp's manifest, in `share/vulkan/icd.d`.
///
/// # Errors
///
/// - `gg.no_sdk`: no `dir`, or a file isn't there or doesn't read.
/// - `gg.sdk_version`: the loader is older than [`OLDEST_LOADER`] or its file names no release.
fn sdk(dir: Option<OsString>) -> Result<Sdk, Failure> {
    let install = "run `gg setup`, or install the Vulkan SDK, 1.4.370.0 or later, and set VULKAN_SDK \
                   to its `macOS` folder, whose loader and KosmicKrisp a macOS bundle holds";
    let missing = |what: String| Failure::new(codes::GG_NO_SDK, format!("{what}; {install}"));
    let dir = dir.filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let dir = dir.ok_or_else(|| missing("VULKAN_SDK isn't set".to_owned()))?;
    let lib = dir.join("lib");
    let link = lib.join(LOADER);
    let loader = fs::canonicalize(&link)
        .map_err(|error| missing(format!("can't find {}: {error}", link.display())))?;
    let release = (loader.file_name().and_then(|name| name.to_str())).and_then(loader_release);
    if !release.is_some_and(|release| release >= OLDEST_LOADER) {
        let message = format!(
            "the Vulkan SDK's loader is {}, older than 1.4.370, or of no release its name gives; \
             {install}",
            loader.display()
        );
        return Err(Failure::new(codes::GG_SDK_VERSION, message));
    }
    let driver = lib.join(DRIVER);
    if !driver.is_file() {
        return Err(missing(format!("{} isn't there", driver.display())));
    }
    let path = dir.join("share/vulkan/icd.d").join(DRIVER_MANIFEST);
    let shipped = fs::read_to_string(&path)
        .map_err(|error| missing(format!("can't read {}: {error}", path.display())))?;
    let manifest = bundled_manifest(&shipped).ok_or_else(|| {
        let what = "isn't a driver's manifest, naming its library in `ICD.library_path`";
        missing(format!("{} {what}", path.display()))
    })?;
    Ok(Sdk {
        loader,
        driver,
        manifest,
    })
}

/// The release in a loader file's `name`: `[1, 4, 370]` for `libvulkan.1.4.370.dylib`.
fn loader_release(name: &str) -> Option<[u32; 3]> {
    let release = name.strip_prefix("libvulkan.")?.strip_suffix(".dylib")?;
    let mut numbers = release.split('.').map(|number| number.parse::<u32>().ok());
    let release = [numbers.next()??, numbers.next()??, numbers.next()??];
    numbers.next().is_none().then_some(release)
}

/// KosmicKrisp's `shipped` manifest with its library at the path from the bundle's manifest
/// directory to `Contents/Frameworks`. `None` if it isn't a driver's manifest (naming its library
/// in `ICD.library_path`).
fn bundled_manifest(shipped: &str) -> Option<String> {
    let mut manifest: Value = serde_json::from_str(shipped).ok()?;
    let library = manifest.get_mut("ICD")?.get_mut("library_path")?;
    if !library.is_string() {
        return None;
    }
    *library = json!(format!("../../../Frameworks/{DRIVER}"));
    let text = serde_json::to_string_pretty(&manifest).ok()?;
    Some(text + "\n")
}

/// The Visual C++ runtime's redist folder.
///
/// It is `var` (`VCToolsRedistDir`, set by a developer prompt). Else it is the newest Visual
/// Studio's, previews included, found by vswhere, at the version
/// `VC/Auxiliary/Build/Microsoft.VCRedistVersion.default.txt` names. A newer runtime runs older
/// builds.
///
/// # Errors
///
/// - `gg.no_redist`: vswhere can't run or finds no Visual Studio, or the version can't be read.
fn redist(var: Option<OsString>) -> Result<PathBuf, Failure> {
    if let Some(dir) = var.filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let failed = |what: String| {
        let message = format!(
            "{what}; a game shipped for Windows holds the Visual C++ runtime, which Visual Studio's \
             C++ tools install"
        );
        Failure::new(codes::GG_NO_REDIST, message)
    };
    let programs = std::env::var_os("ProgramFiles(x86)").unwrap_or_default();
    let vswhere = Path::new(&programs).join("Microsoft Visual Studio/Installer/vswhere.exe");
    let found = (Command::new(&vswhere))
        .args(["-latest", "-prerelease", "-products", "*"])
        .args(["-property", "installationPath"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| failed(format!("can't run {}: {error}", vswhere.display())))?;
    let install = String::from_utf8_lossy(&found.stdout).trim().to_owned();
    if !found.status.success() || install.is_empty() {
        return Err(failed(format!(
            "{} found no Visual Studio",
            vswhere.display()
        )));
    }
    let install = PathBuf::from(install);
    let default = install.join("VC/Auxiliary/Build/Microsoft.VCRedistVersion.default.txt");
    let version = fs::read_to_string(&default)
        .map_err(|error| failed(format!("can't read {}: {error}", default.display())))?;
    Ok(install.join("VC/Redist/MSVC").join(version.trim()))
}

/// The [`RUNTIME`] DLLs in `redist`'s `<arch>/Microsoft.VC*.CRT`.
///
/// # Errors
///
/// - `gg.no_redist`: that folder or a DLL isn't there.
fn runtime(redist: &Path, arch: &str) -> Result<Vec<PathBuf>, Failure> {
    let failed = |what: String| {
        let message = format!("{what}, the Visual C++ runtime a game shipped for Windows holds");
        Failure::new(codes::GG_NO_REDIST, message)
    };
    let arch_dir = redist.join(arch);
    let crt = fs::read_dir(&arch_dir)
        .map_err(|error| failed(format!("can't read {}: {error}", arch_dir.display())))?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .find(|path| {
            (path.file_name().and_then(|name| name.to_str()))
                .is_some_and(|name| name.starts_with("Microsoft.VC") && name.ends_with(".CRT"))
        })
        .ok_or_else(|| failed(format!("{} holds no Microsoft.VC*.CRT", arch_dir.display())))?;
    let dlls = RUNTIME.map(|dll| crt.join(dll));
    if let Some(missing) = dlls.iter().find(|dll| !dll.is_file()) {
        return Err(failed(format!("{} isn't there", missing.display())));
    }
    Ok(dlls.into())
}

/// Checks that cargo-about runs in the workspace root `root`.
///
/// # Errors
///
/// - `gg.notices`: cargo-about doesn't run. The message says how to install it.
fn about(root: &Path) -> Result<(), Failure> {
    let ran = (build::cargo(Some(root)).args(["about", "--version"]))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if ran.is_ok_and(|status| status.success()) {
        return Ok(());
    }
    let message = format!(
        "cargo-about, which writes a shipped game's notices, doesn't run: install it, `gg setup` \
         or `cargo install --locked --features cli cargo-about@{CARGO_ABOUT}`"
    );
    Err(Failure::new(codes::GG_NOTICES, message))
}

/// The licenses of the crates the game at `manifest` (workspace `root`) ships with, for gg's OS and
/// architecture.
///
/// cargo-about writes them into `out`, with `about.toml` and [`LICENSES_TEMPLATE`]. The template is
/// written beside `out`, because cargo-about reads templates only from files. cargo-about runs
/// offline with `Cargo.lock` as is, because [`build::package_locked`] fetched what the lock names.
/// Its log goes to stderr.
///
/// # Errors
///
/// - `gg.notices`: rustc can't say what it builds for, the template can't be written, cargo-about
///   fails (for example for a license `about.toml` doesn't accept) or its output can't be read.
fn licenses(root: &Path, manifest: &Path, out: &Path) -> Result<String, Failure> {
    let failed = |what: String| Failure::new(codes::GG_NOTICES, what);
    let rustc = (Command::new("rustc").arg("-vV").current_dir(root))
        .output()
        .map_err(|error| failed(format!("can't run rustc: {error}")))?;
    let version = String::from_utf8_lossy(&rustc.stdout);
    let host = (version.lines()).find_map(|line| line.strip_prefix("host: "));
    let host = host.ok_or_else(|| failed("`rustc -vV` named no host".to_owned()))?;
    let template = out.with_extension("hbs");
    // The target directory, which nothing has made before a first build.
    if let Some(dir) = out.parent() {
        fs::create_dir_all(dir)
            .map_err(|error| failed(format!("can't make {}: {error}", dir.display())))?;
    }
    fs::write(&template, LICENSES_TEMPLATE)
        .map_err(|error| failed(format!("can't write {}: {error}", template.display())))?;
    // To a file, because cargo-about refuses a pipe where it finds PowerShell. PowerShell would
    // re-encode the output.
    let status = (build::cargo(Some(root)).args(["about", "generate", "--fail", "--frozen"]))
        .args(["--no-default-features", "--target", host])
        .arg("--config")
        .arg(root.join("about.toml"))
        .arg("--manifest-path")
        .arg(manifest)
        .arg("--output-file")
        .arg(out)
        .arg(&template)
        .stdout(io::stderr())
        .status()
        .map_err(|error| failed(format!("can't run cargo-about: {error}")))?;
    if !status.success() {
        let message = format!(
            "cargo-about couldn't write the notices of {}, as it said above; a license the \
             workspace's about.toml doesn't accept is added to its `accepted` once someone has \
             read it, the game's own license too",
            manifest.display()
        );
        return Err(failed(message));
    }
    fs::read_to_string(out)
        .map_err(|error| failed(format!("can't read {}: {error}", out.display())))
}

/// NOTICES.txt for game `name` of `version`.
///
/// - Its `credits` (`CREDITS.txt` beside its manifest), if any.
/// - The crates' `licenses`.
/// - With `bundled`, the loader's and KosmicKrisp's licenses.
fn notices(
    name: &str,
    version: &str,
    credits: Option<&str>,
    licenses: &str,
    bundled: bool,
) -> String {
    const RULE: &str =
        "================================================================================";
    let mut text = format!("{name} {version}\n");
    let bundled = bundled.then_some(BUNDLED_NOTICES).into_iter().flatten();
    for part in credits.into_iter().chain([licenses]) {
        text.push('\n');
        text.push_str(part.trim_end());
        text.push('\n');
    }
    for part in bundled {
        text.push_str(&format!("\n{RULE}\n{}\n", part.trim_end()));
    }
    text
}

/// How a build's debug info is kept apart from what players get.
enum Kept {
    /// Windows: the linker's PDB.
    Pdb(PathBuf),
    /// Linux: the executable as built; players get a [`strip`]ped copy.
    Built,
    /// macOS: a [`dsym`].
    Dsym,
}

/// The files of game `name`'s symbols folder: `build.txt`, and more per `kept`.
///
/// - Windows: `exe`, named as players' is, and its PDB.
/// - Linux: `exe`.
/// - macOS: nothing more, because the dSYM is made in the folder once it's laid out.
fn symbols(name: &str, exe: &Path, kept: &Kept, build: String) -> Vec<(String, Content)> {
    let mut files = Vec::new();
    let extension = (exe.extension())
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    match kept {
        Kept::Pdb(pdb) => {
            let file = pdb.file_name().unwrap_or_default().to_string_lossy();
            files.push((format!("{name}{extension}"), Content::Copy(exe.to_owned())));
            files.push((file.into_owned(), Content::Copy(pdb.clone())));
        }
        Kept::Built => files.push((name.to_owned(), Content::Copy(exe.to_owned()))),
        Kept::Dsym => {}
    }
    files.push(("build.txt".to_owned(), Content::Bytes(build.into_bytes())));
    files
}

/// `build.txt`, saying which build the symbols are of: the `source` digest if any, and gg's OS and
/// architecture. A log's `Starting GGEngine` line says the same.
fn build_text(game: &str, version: &str, source: Option<&str>) -> String {
    let mut text = format!("game {game}\nversion {version}\n");
    if let Some(source) = source {
        text.push_str(&format!("source {source}\n"));
    }
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    text.push_str(&format!("os {os}\narch {arch}\n"));
    text
}

/// The PDB beside `exe`, which rustc names after the crate with `_` for `-`.
///
/// # Errors
///
/// - `gg.symbols`: it isn't there.
fn pdb(exe: &Path) -> Result<PathBuf, Failure> {
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    let pdb = exe.with_file_name(format!("{}.pdb", stem.replace('-', "_")));
    if !pdb.is_file() {
        let message = format!("the build left no PDB, {}", pdb.display());
        return Err(Failure::new(codes::GG_SYMBOLS, message));
    }
    Ok(pdb)
}

/// A copy of `exe` beside it without debug info, which players get: `gg-shards-stripped`. Its
/// symbols stay, and name functions in a panic's backtrace.
///
/// # Errors
///
/// - `gg.symbols`: objcopy can't run or fails.
fn strip(exe: &Path) -> Result<PathBuf, Failure> {
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    let stripped = exe.with_file_name(format!("{name}-stripped"));
    let mut objcopy = Command::new("objcopy");
    objcopy.arg("--strip-debug").args([exe, &stripped]);
    tool(objcopy, "objcopy")?;
    Ok(stripped)
}

/// A copy at `out` of the dSYM rustc made beside `exe` as it linked ([`shipping`]).
///
/// Its dsymutil ran while the objects of Luau, VMA and zstd still existed. A dsymutil run
/// afterwards finds those objects removed, and leaves their lines out.
///
/// # Errors
///
/// - `gg.symbols`: the build left no dSYM, or it can't be copied.
fn dsym(exe: &Path, out: &Path) -> Result<(), Failure> {
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    let made = exe.with_file_name(format!("{name}.dSYM"));
    if !made.is_dir() {
        let message = format!("the build left no dSYM, {}", made.display());
        return Err(Failure::new(codes::GG_SYMBOLS, message));
    }
    copy_dir(&made, out).map_err(|error| {
        let message = format!(
            "can't copy {} to {}: {error}",
            made.display(),
            out.display()
        );
        Failure::new(codes::GG_SYMBOLS, message)
    })
}

/// Copies directory `from` to `to`, following links. It makes `to`.
fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (from, to) = (entry.path(), to.join(entry.file_name()));
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Runs `command`, tool `name`, with its stdout on stderr, keeping stdout for gg's line.
///
/// # Errors
///
/// - `gg.symbols`: it can't run or fails.
fn tool(mut command: Command, name: &str) -> Result<(), Failure> {
    let failed = |what: String| Failure::new(codes::GG_SYMBOLS, what);
    let status = (command.stdout(io::stderr()).status())
        .map_err(|error| failed(format!("can't run {name}: {error}")))?;
    if !status.success() {
        return Err(failed(format!("{name} failed, as it said above")));
    }
    Ok(())
}

fn at(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_owned(), |at, part| at.join(part))
}

/// Lays `files` out in `out`, and returns each path and size. It empties `out` first, so `out`
/// holds nothing else.
///
/// # Errors
///
/// - `gg.ship`: `out` can't be emptied or a file can't be written, naming it.
fn lay_out(out: &Path, files: &[(String, Content)]) -> Result<Vec<Value>, Failure> {
    let failed = |path: &Path, error: io::Error| {
        Failure::new(
            codes::GG_SHIP,
            format!("can't lay out {}: {error}", path.display()),
        )
    };
    match fs::remove_dir_all(out) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(failed(out, error)),
        _ => {}
    }
    let mut laid = Vec::new();
    for (path, content) in files {
        let to = at(out, path);
        let wrote = fs::create_dir_all(to.parent().unwrap_or(out)).and_then(|()| match content {
            Content::Copy(from) => fs::copy(from, &to),
            Content::Bytes(bytes) => fs::write(&to, bytes).map(|()| bytes.len() as u64),
        });
        let bytes = wrote.map_err(|error| failed(&to, error))?;
        laid.push(json!({"path": path, "bytes": bytes}));
    }
    Ok(laid)
}

/// A Windows executable's Authenticode signature, as the environment asks for one.
#[derive(Debug, PartialEq)]
struct Authenticode {
    /// The certificate's SHA-1 thumbprint ([`SIGN_CERT`]).
    thumbprint: String,
    /// The timestamp server's URL ([`SIGN_TIMESTAMP`]).
    timestamp: String,
}

impl Authenticode {
    /// The signature [`SIGN_CERT`] asks for, if it's set and not empty. `var` reads the
    /// environment.
    fn of(var: &dyn Fn(&str) -> Option<OsString>) -> Option<Self> {
        let given = |name| {
            let value = var(name)?.to_string_lossy().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        Some(Self {
            thumbprint: given(SIGN_CERT)?,
            timestamp: given(SIGN_TIMESTAMP).unwrap_or_else(|| TIMESTAMP.to_owned()),
        })
    }

    /// signtool's arguments that sign `exe`: SHA-256 digests for the file and the timestamp,
    /// with the certificate the thumbprint finds in the stores.
    fn args(&self, exe: &Path) -> Vec<OsString> {
        let args = ["sign", "/fd", "SHA256", "/sha1", &self.thumbprint];
        let timestamp = ["/tr", &self.timestamp, "/td", "SHA256"];
        let args = args.into_iter().chain(timestamp).map(OsString::from);
        args.chain([exe.as_os_str().to_owned()]).collect()
    }

    /// Signs `exe` with signtool, which a Visual Studio developer prompt has on its `PATH`.
    ///
    /// # Errors
    ///
    /// - `gg.sign`: signtool can't run or fails, as for a thumbprint no store holds.
    fn sign(&self, exe: &Path) -> Result<(), Failure> {
        let args = self.args(exe);
        let shown = format!("signtool sign /sha1 {} {}", self.thumbprint, exe.display());
        let failed = |what: String| Failure::new(codes::GG_SIGN, what);
        let status = (Command::new("signtool").args(&args))
            .stdout(io::stderr())
            .status()
            .map_err(|error| failed(format!("can't run `{shown}`: {error}")))?;
        if !status.success() {
            return Err(failed(format!("`{shown}` failed, as it said above")));
        }
        Ok(())
    }
}

/// Signs the app bundle `app` ad hoc, then verifies it strictly, like Gatekeeper does.
///
/// It signs inside out, because `--deep` is deprecated for signing: each of its `libraries`, then
/// the bundle. It uses no hardened runtime, because with one the app would load no library a team
/// of its own didn't sign.
///
/// # Errors
///
/// - `gg.sign`: codesign can't run or fails.
fn sign(app: &Path, libraries: &[PathBuf]) -> Result<(), Failure> {
    for path in libraries.iter().map(PathBuf::as_path).chain([app]) {
        codesign(&["--force", "--sign", "-"], path)?;
    }
    codesign(&["--verify", "--deep", "--strict", "--verbose=2"], app)
}

/// Runs codesign with `args` on `path`, its stdout on stderr, keeping stdout for gg's line.
///
/// # Errors
///
/// - `gg.sign`: it can't run or fails.
fn codesign(args: &[&str], path: &Path) -> Result<(), Failure> {
    let shown = format!("codesign {} {}", args.join(" "), path.display());
    let failed = |what: String| Failure::new(codes::GG_SIGN, what);
    let status = (Command::new("codesign").args(args).arg(path))
        .stdout(io::stderr())
        .status()
        .map_err(|error| failed(format!("can't run `{shown}`: {error}")))?;
    if !status.success() {
        return Err(failed(format!("`{shown}` failed, as it said above")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gg-ship-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        dir
    }

    /// KosmicKrisp's manifest as the Vulkan SDK ships it.
    const SHIPPED: &str = r#"{
        "file_format_version": "1.0.1",
        "ICD": {
            "library_path": "../../../lib/libvulkan_kosmickrisp.dylib",
            "api_version": "1.4.335",
            "is_portability_driver": false
        }
    }"#;

    fn shards<'a>(exe: &'a Path, runtime: &'a [PathBuf], bundle: Option<&'a Bundle>) -> Folder<'a> {
        Folder {
            identifier: "com.ggengine.shards".to_owned(),
            name: "Shards",
            version: "0.1.0",
            exe,
            ggpk: Path::new("/t/gg-shards.ggpk"),
            notices: "Shards 0.1.0\n".to_owned(),
            runtime,
            bundle,
        }
    }

    #[test]
    fn a_folder_holds_the_game_by_its_name_beside_its_package_and_notices() {
        let ggpk = Content::Copy(PathBuf::from("/t/gg-shards.ggpk"));
        let notices = Content::Bytes(b"Shards 0.1.0\n".to_vec());
        // On Linux, the stripped copy.
        let stripped = Path::new("/t/gg-shards-stripped");
        let folder = files(&shards(stripped, &[], None));
        assert_eq!(
            folder,
            [
                ("Shards".to_owned(), Content::Copy(stripped.to_owned())),
                ("Shards.ggpk".to_owned(), ggpk),
                ("NOTICES.txt".to_owned(), notices),
            ]
        );
        // On Windows, the runtime beside it.
        let exe = Path::new("/t/gg-shards.exe");
        let runtime = RUNTIME.map(|dll| Path::new("/crt").join(dll));
        let folder = files(&shards(exe, &runtime, None));
        let paths: Vec<&str> = folder.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Shards.exe",
                "Shards.ggpk",
                "vcruntime140.dll",
                "vcruntime140_1.dll",
                "msvcp140.dll",
                "NOTICES.txt",
            ]
        );
        assert_eq!(folder[0].1, Content::Copy(exe.to_owned()));
        assert_eq!(folder[3].1, Content::Copy(runtime[1].clone()));
    }

    #[test]
    fn a_bundle_holds_the_game_its_icon_and_the_sdk_with_its_notices_beside_it() {
        let sdk = Sdk {
            loader: PathBuf::from("/sdk/lib/libvulkan.1.4.370.dylib"),
            driver: PathBuf::from("/sdk/lib/libvulkan_kosmickrisp.dylib"),
            manifest: "{}\n".to_owned(),
        };
        let icon = icns(Path::new("icon.png"), &png_header(256, 256)).expect("an icns");
        let bundle = Bundle {
            sdk,
            icon: Some(icon.clone()),
        };
        let exe = Path::new("/t/gg-shards");
        let bundled = files(&shards(exe, &[], Some(&bundle)));
        let paths: Vec<&str> = bundled.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Shards.app/Contents/Info.plist",
                "Shards.app/Contents/MacOS/Shards",
                "Shards.app/Contents/Resources/Shards.ggpk",
                "Shards.app/Contents/Resources/vulkan/icd.d/libkosmickrisp_icd.json",
                "Shards.app/Contents/Frameworks/libvulkan.1.dylib",
                "Shards.app/Contents/Frameworks/libvulkan_kosmickrisp.dylib",
                "Shards.app/Contents/Resources/Shards.icns",
                "NOTICES.txt",
            ]
        );
        let content = |at: usize| &bundled[at].1;
        assert_eq!(content(1), &Content::Copy(exe.to_owned()));
        assert_eq!(content(3), &Content::Bytes(b"{}\n".to_vec()));
        assert_eq!(content(4), &Content::Copy(bundle.sdk.loader.clone()));
        assert_eq!(content(5), &Content::Copy(bundle.sdk.driver.clone()));
        assert_eq!(content(6), &Content::Bytes(icon));
        let Content::Bytes(plist) = content(0) else {
            panic!("the Info.plist's text");
        };
        let plist = String::from_utf8_lossy(plist);
        assert!(plist.contains("<string>Shards</string>"), "{plist}");
        assert!(plist.contains("<string>Shards.icns</string>"), "{plist}");
        // Without an icon, there's none, and the Info.plist names none.
        let bundle = Bundle {
            icon: None,
            ..bundle
        };
        let bundled = files(&shards(exe, &[], Some(&bundle)));
        assert!(!bundled.iter().any(|(path, _)| path.ends_with(".icns")));
        let Content::Bytes(plist) = &bundled[0].1 else {
            panic!("the Info.plist's text");
        };
        assert!(!String::from_utf8_lossy(plist).contains("CFBundleIconFile"));
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend(width.to_be_bytes());
        png.extend(height.to_be_bytes());
        png.extend([8, 6, 0, 0, 0]);
        png
    }

    #[test]
    fn an_icns_holds_the_png_as_its_256_pixel_entry() {
        let png = png_header(256, 256);
        let built = icns(Path::new("icon.png"), &png).expect("a 256x256 PNG");
        let mut want = b"icns".to_vec();
        want.extend((16 + png.len() as u32).to_be_bytes());
        want.extend(b"ic08");
        want.extend((8 + png.len() as u32).to_be_bytes());
        want.extend(&png);
        assert_eq!(built, want);
        for wrong in [
            b"not a png".to_vec(),
            b"\x89PNG\r\n\x1a\nshort".to_vec(),
            png_header(128, 256),
            png_header(512, 512),
        ] {
            let err = icns(Path::new("icon.png"), &wrong).expect_err("refused");
            assert_eq!(err.code, codes::GG_SHIP.as_str());
        }
    }

    #[test]
    fn the_info_plist_names_the_game_and_its_version_and_keeps_the_loader_in_the_bundle() {
        let plist = info_plist("com.ggengine.shards", "Shards", "0.1.0", "Shards", true);
        let entry = |key: &str, value: &str| format!("<key>{key}</key>\n    {value}\n");
        for (key, value) in [
            ("CFBundleExecutable", "<string>Shards</string>"),
            ("CFBundleIconFile", "<string>Shards.icns</string>"),
            ("CFBundleIdentifier", "<string>com.ggengine.shards</string>"),
            ("CFBundleInfoDictionaryVersion", "<string>6.0</string>"),
            ("CFBundleName", "<string>Shards</string>"),
            ("CFBundlePackageType", "<string>APPL</string>"),
            ("CFBundleShortVersionString", "<string>0.1.0</string>"),
            ("CFBundleVersion", "<string>0.1.0</string>"),
            (
                "LSApplicationCategoryType",
                "<string>public.app-category.games</string>",
            ),
            ("LSMinimumSystemVersion", "<string>26.0</string>"),
            ("NSHighResolutionCapable", "<true/>"),
        ] {
            assert!(plist.contains(&entry(key, value)), "{key} in {plist}");
        }
        let environment = "<key>LSEnvironment</key>\n    <dict>\n        \
                           <key>VK_LOADER_SEARCH_ONLY_IN_BUNDLE</key>\n        \
                           <string>1</string>\n    </dict>\n";
        assert!(plist.contains(environment), "{plist}");
        // Only a version's numbers, a name cut to 15 characters, and an executable's name escaped.
        let plist = info_plist(
            "com.studio.long",
            "A_very_long_game_name",
            "1.2.3-beta.1+7",
            "A&b",
            false,
        );
        for value in [
            "<string>1.2.3</string>",
            "<string>com.studio.long</string>",
            "<string>A_very_long_gam</string>",
            "<string>A&amp;b</string>",
        ] {
            assert!(plist.contains(value), "{value} in {plist}");
        }
        assert!(!plist.contains("CFBundleIconFile"), "{plist}");
        let escaped_plist = info_plist("com.a&b.<c>", "Rock & <Roll>!!XYZ", "1.0&2-rc", "E", true);
        for value in [
            "<string>com.a&amp;b.&lt;c&gt;</string>",
            "<string>Rock &amp; &lt;Roll&gt;!!</string>",
            "<string>1.0&amp;2</string>",
            "<string>Rock &amp; &lt;Roll&gt;!!XYZ.icns</string>",
        ] {
            assert!(escaped_plist.contains(value), "{value} in {escaped_plist}");
        }
    }

    /// A game ships under its own identifier, or the engine's without one, and never under a new
    /// game's placeholder.
    #[test]
    fn a_game_ships_under_an_identifier_of_its_own() {
        let mut project = crate::new::project("my_game");
        let refused = identified(&project, Path::new("games/my_game")).expect_err("refused");
        assert_eq!(refused.code, codes::GG_SHIP.as_str());
        for named in ["project.ron", "com.example.my-game", "com.<studio>.my-game"] {
            assert!(refused.message.contains(named), "{named}: {refused:?}");
        }
        project.identifier = Some("Com.Example.Other".to_owned());
        assert!(identified(&project, Path::new(".")).is_err(), "in any case");
        for (identifier, bundle) in [
            (Some("com.studio.game"), "com.studio.game"),
            (Some("com.examples.game"), "com.examples.game"),
            (None, "com.ggengine.my-game"),
        ] {
            project.identifier = identifier.map(str::to_owned);
            assert_eq!(identified(&project, Path::new(".")), Ok(()), "{bundle}");
            assert_eq!(bundle_identifier(&project), bundle);
        }
    }

    #[test]
    fn kosmickrisps_manifest_names_its_library_in_the_bundle_and_keeps_the_rest() {
        let bundled = bundled_manifest(SHIPPED).expect("a manifest");
        let bundled: Value = serde_json::from_str(&bundled).expect("JSON");
        let mut want: Value = serde_json::from_str(SHIPPED).expect("JSON");
        want["ICD"]["library_path"] = json!("../../../Frameworks/libvulkan_kosmickrisp.dylib");
        assert_eq!(bundled, want);
        for refused in [
            "{not json",
            r#"{"ICD": {}}"#,
            r#"{"ICD": {"library_path": 7}}"#,
            "[]",
        ] {
            assert_eq!(bundled_manifest(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_loaders_release_is_its_files_name() {
        assert_eq!(
            loader_release("libvulkan.1.4.370.dylib"),
            Some(OLDEST_LOADER)
        );
        assert!(loader_release("libvulkan.1.4.363.dylib") < Some(OLDEST_LOADER));
        assert!(loader_release("libvulkan.1.10.0.dylib") > Some(OLDEST_LOADER));
        for name in [
            "libvulkan.1.dylib",
            "libvulkan.1.4.dylib",
            "libvulkan.1.4.370.1.dylib",
            "libvulkan.1.4.x.dylib",
            "libMoltenVK.dylib",
        ] {
            assert_eq!(loader_release(name), None, "{name}");
        }
    }

    /// Without `VULKAN_SDK`, or an SDK lacking a loader, there's nothing to bundle.
    #[test]
    fn an_sdk_that_isnt_there_is_refused() {
        let empty = scratch("empty-sdk");
        let refused = [None, Some(OsString::new()), Some(empty.clone().into())]
            .map(|dir| sdk(dir).err().map(|failure| failure.code));
        let _ = fs::remove_dir_all(&empty);
        let no_sdk = |code: &Option<String>| code.as_deref() == Some(codes::GG_NO_SDK.as_str());
        assert!(refused.iter().all(no_sdk), "{refused:?}");
    }

    /// The loader is the file the link names, and that file's name gives its release. An older
    /// release is refused.
    #[cfg(unix)]
    #[test]
    fn an_sdks_loader_is_the_file_its_link_names_of_a_release_new_enough() {
        let fake = |release: &str| {
            let dir = scratch(&format!("sdk-{release}"));
            let (lib, icd) = (dir.join("lib"), dir.join("share/vulkan/icd.d"));
            fs::create_dir_all(&lib).expect("a directory");
            fs::create_dir_all(&icd).expect("a directory");
            let file = format!("libvulkan.{release}.dylib");
            fs::write(lib.join(&file), b"loader").expect("written");
            std::os::unix::fs::symlink(&file, lib.join(LOADER)).expect("linked");
            fs::write(lib.join(DRIVER), b"driver").expect("written");
            fs::write(icd.join(DRIVER_MANIFEST), SHIPPED).expect("written");
            dir
        };
        let (new, old) = (fake("1.4.370"), fake("1.4.363"));
        let found = sdk(Some(new.clone().into()));
        let refused = sdk(Some(old.clone().into()))
            .err()
            .map(|failure| failure.code);
        let canonical = |path: PathBuf| fs::canonicalize(path).expect("there");
        let want = Sdk {
            loader: canonical(new.join("lib/libvulkan.1.4.370.dylib")),
            driver: new.join("lib").join(DRIVER),
            manifest: bundled_manifest(SHIPPED).expect("a manifest"),
        };
        let _ = (fs::remove_dir_all(&new), fs::remove_dir_all(&old));
        assert_eq!(found, Ok(want));
        assert_eq!(refused.as_deref(), Some(codes::GG_SDK_VERSION.as_str()));
    }

    /// The runtime is in the architecture's CRT folder, not onecore's (other Windows editions).
    #[test]
    fn the_runtime_is_found_in_the_architectures_crt_folder() {
        let redist = scratch("redist");
        for dir in ["x64/Microsoft.VC145.CRT", "onecore/x64/Microsoft.VC145.CRT"] {
            fs::create_dir_all(redist.join(dir)).expect("a directory");
            for dll in RUNTIME {
                fs::write(redist.join(dir).join(dll), b"dll").expect("written");
            }
        }
        fs::write(redist.join("x64/vc_redist.x64.exe"), b"installer").expect("written");
        let found = runtime(&redist, "x64");
        let want: Vec<PathBuf> = RUNTIME
            .iter()
            .map(|dll| redist.join("x64/Microsoft.VC145.CRT").join(dll))
            .collect();
        let arm = runtime(&redist, "arm64").err().map(|failure| failure.code);
        fs::remove_file(redist.join("x64/Microsoft.VC145.CRT/vcruntime140_1.dll"))
            .expect("removed");
        let short = runtime(&redist, "x64").err().map(|failure| failure.code);
        let _ = fs::remove_dir_all(&redist);
        assert_eq!(found, Ok(want));
        assert_eq!(arm.as_deref(), Some(codes::GG_NO_REDIST.as_str()));
        assert_eq!(short.as_deref(), Some(codes::GG_NO_REDIST.as_str()));
    }

    #[test]
    fn the_notices_name_the_game_then_its_credits_then_the_licenses() {
        let notices_of =
            |credits, bundled| notices("Shards", "0.1.0", credits, "Licenses.\n\n", bundled);
        assert_eq!(
            notices_of(Some("Credits.\n"), false),
            "Shards 0.1.0\n\nCredits.\n\nLicenses.\n"
        );
        assert_eq!(notices_of(None, false), "Shards 0.1.0\n\nLicenses.\n");
        let bundled = notices_of(None, true);
        assert!(
            bundled.starts_with("Shards 0.1.0\n\nLicenses.\n\n====="),
            "{bundled}"
        );
        for part in BUNDLED_NOTICES {
            assert!(bundled.contains(part.trim_end()), "{part}");
        }
        assert!(BUNDLED_NOTICES[0].contains("Apache License"));
        assert!(BUNDLED_NOTICES[1].contains("MIT License"));
    }

    #[test]
    fn the_symbols_are_the_os_s_own_with_the_build_they_are_of() {
        let pdb = PathBuf::from("/t/gg_shards.pdb");
        let build = || "game shards\n".to_owned();
        let paths = |files: Vec<(String, Content)>| -> Vec<String> {
            files.into_iter().map(|(path, _)| path).collect()
        };
        let windows = symbols(
            "Shards",
            Path::new("/t/gg-shards.exe"),
            &Kept::Pdb(pdb.clone()),
            build(),
        );
        assert_eq!(windows[1], ("gg_shards.pdb".to_owned(), Content::Copy(pdb)));
        assert_eq!(paths(windows), ["Shards.exe", "gg_shards.pdb", "build.txt"]);
        let linux = symbols("Shards", Path::new("/t/gg-shards"), &Kept::Built, build());
        assert_eq!(linux[0].1, Content::Copy(PathBuf::from("/t/gg-shards")));
        assert_eq!(paths(linux), ["Shards", "build.txt"]);
        let macos = symbols("Shards", Path::new("/t/gg-shards"), &Kept::Dsym, build());
        assert_eq!(
            macos,
            [("build.txt".to_owned(), Content::Bytes(build().into_bytes()))]
        );
        let text = build_text("shards", "0.1.0", Some("5c7cd8abeeed5f44"));
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let want =
            format!("game shards\nversion 0.1.0\nsource 5c7cd8abeeed5f44\nos {os}\narch {arch}\n");
        assert_eq!(text, want);
        assert!(!build_text("shards", "0.1.0", None).contains("source"));
    }

    #[test]
    fn a_pdb_is_named_after_the_crate_and_its_absence_is_refused() {
        let dir = scratch("pdb");
        let exe = dir.join("gg-shards.exe");
        let missing = pdb(&exe).err().map(|failure| failure.code);
        fs::write(dir.join("gg_shards.pdb"), b"pdb").expect("written");
        let found = pdb(&exe);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(missing.as_deref(), Some(codes::GG_SYMBOLS.as_str()));
        assert_eq!(found, Ok(dir.join("gg_shards.pdb")));
    }

    #[test]
    fn a_dsym_is_copied_whole_and_its_absence_is_refused() {
        let dir = scratch("dsym");
        let exe = dir.join("gg-shards");
        let missing = dsym(&exe, &dir.join("out"))
            .err()
            .map(|failure| failure.code);
        let dwarf = dir.join("gg-shards.dSYM/Contents/Resources/DWARF");
        fs::create_dir_all(&dwarf).expect("made");
        fs::write(dwarf.join("gg_shards-1"), b"dwarf").expect("written");
        let copied = dsym(&exe, &dir.join("out/Shards.dSYM"));
        let held = fs::read(dir.join("out/Shards.dSYM/Contents/Resources/DWARF/gg_shards-1"));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(missing.as_deref(), Some(codes::GG_SYMBOLS.as_str()));
        assert!(copied.is_ok());
        assert_eq!(held.expect("copied"), b"dwarf");
    }

    /// A shipping build takes the lock as it is, and remaps cargo's home, the workspace and an
    /// engine outside it, so the game names none of the build machine's folders.
    #[test]
    fn a_shipping_build_is_locked_and_names_no_folder_of_the_machine() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                (pairs.iter())
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        let root = Path::new("/w/game");
        let home = env(&[("HOME", "/home/ada")]);
        let remapped = remaps(root, Some(Path::new("/w/engine")), &home);
        let want = [
            (PathBuf::from("/home/ada/.cargo"), "/cargo"),
            (PathBuf::from("/w/game"), "/src"),
            (PathBuf::from("/w/engine"), "/engine"),
        ];
        assert_eq!(remapped, want);
        // An engine that is the workspace, and a cargo home set apart.
        let set = env(&[("HOME", "/home/ada"), ("CARGO_HOME", "/opt/cargo")]);
        let remapped = remaps(root, Some(root), &set);
        let want = [
            (PathBuf::from("/opt/cargo"), "/cargo"),
            (PathBuf::from("/w/game"), "/src"),
        ];
        assert_eq!(remapped, want);
        assert_eq!(remaps(root, None, &env(&[])), [(root.to_owned(), "/src")]);

        let quoted = [(PathBuf::from("/a \"b\""), "/src")];
        let args = shipping(&quoted, None);
        assert!(args.iter().any(|arg| arg == "--locked"), "{args:?}");
        let at = args
            .iter()
            .position(|arg| arg.starts_with("build.rustflags="));
        let flags = &args[at.expect("rustflags")];
        assert_eq!(args[at.expect("rustflags") - 1], "--config");
        assert_eq!(
            flags,
            "build.rustflags=[\"--remap-path-prefix=/a \\\"b\\\"=/src\"]"
        );
        assert!(
            !shipping(&[], None)
                .iter()
                .any(|arg| arg.contains("rustflags"))
        );
    }

    /// Luau's C++ ships without its asserts and with the machine's folders mapped, keeping the
    /// flags the build takes otherwise. A config that forces its flags gets them as its value.
    #[test]
    fn luau_ships_without_asserts_or_the_machines_folders() {
        let remaps = [
            (PathBuf::from("/home/ada/.cargo"), "/cargo"),
            (PathBuf::from("/home/ada/my games/w"), "/src"),
        ];
        let flags = luau_flags("-ffp-contract=off", &remaps, false);
        assert_eq!(
            flags,
            "-ffp-contract=off -DNDEBUG -ffile-prefix-map=/home/ada/.cargo=/cargo"
        );
        assert_eq!(luau_flags("", &remaps, true), "-DNDEBUG");
        // The engine's config gives it already.
        let engine = "-ffp-contract=off -DNDEBUG";
        assert_eq!(luau_flags(engine, &[], true), engine);
        // The contract gg-engine's build checks still holds.
        let var = |name: &str| (name == "LUAU_CXXFLAGS").then(|| flags.clone());
        let host = "aarch64-apple-darwin";
        assert!(gg_api::build::check_cxx_contract(host, host, var).is_ok());
        let args = shipping(&[], Some("-DNDEBUG -x=\"y\""));
        let at = args
            .iter()
            .position(|arg| arg.starts_with("env.LUAU_CXXFLAGS."));
        assert_eq!(args[at.expect("Luau's flags") - 1], "--config");
        assert_eq!(
            args[at.expect("Luau's flags")],
            "env.LUAU_CXXFLAGS.value=\"-DNDEBUG -x=\\\"y\\\"\""
        );
    }

    /// A game whose manifest names no license is refused before its build, because its notices
    /// would fail after it.
    /// A Windows executable is signed only when the environment names a certificate, timestamped
    /// by DigiCert's server unless another is named.
    #[test]
    fn windows_signs_with_the_certificate_the_environment_names() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                let found = vars.iter().find(|(var, _)| *var == name);
                found.map(|(_, value)| OsString::from(value))
            }
        };
        assert_eq!(Authenticode::of(&env(&[])), None);
        assert_eq!(Authenticode::of(&env(&[(SIGN_CERT, " ")])), None);
        let named = Authenticode::of(&env(&[(SIGN_CERT, "ab12")])).expect("a signature");
        assert_eq!(named.timestamp, TIMESTAMP);
        let vars = &[(SIGN_CERT, "ab12"), (SIGN_TIMESTAMP, "http://ts.example")];
        let signing = Authenticode::of(&env(vars)).expect("a signature");
        let args = signing.args(Path::new("Shards.exe"));
        let args: Vec<&str> = args.iter().map(|arg| arg.to_str().expect("text")).collect();
        assert_eq!(
            args,
            [
                "sign",
                "/fd",
                "SHA256",
                "/sha1",
                "ab12",
                "/tr",
                "http://ts.example",
                "/td",
                "SHA256",
                "Shards.exe"
            ]
        );
    }

    #[test]
    fn a_game_without_a_license_is_refused() {
        let manifest = Path::new("/w/game/Cargo.toml");
        assert_eq!(licensed(manifest, true), Ok(()));
        let refused = licensed(manifest, false).expect_err("refused");
        assert_eq!(refused.code, codes::GG_SHIP.as_str());
        assert!(refused.message.contains("/w/game/Cargo.toml"), "{refused}");
        assert!(refused.message.contains("`license"), "{refused}");
    }

    /// In the engine's workspace, the cooker is built with the workspace's. Outside it, the cooker
    /// is built apart.
    #[test]
    fn the_cooker_is_the_engines_built_apart_for_an_engine_outside() {
        let args = |engine: &str, root: &str| -> Vec<PathBuf> {
            let target = Path::new(root).join("target");
            let args = cooker(Path::new(engine), Path::new(root), &target, false);
            args.into_iter().map(PathBuf::from).collect()
        };
        let paths = |args: &[&str]| -> Vec<PathBuf> { args.iter().map(PathBuf::from).collect() };
        let inside = ["run", "--manifest-path", "/w/tools/cook/Cargo.toml", "--"];
        assert_eq!(args("/w", "/w"), paths(&inside));
        let outside = [
            "run",
            "--manifest-path",
            "/e/tools/cook/Cargo.toml",
            "--target-dir",
            "/g/target/gg-cook",
            "--",
        ];
        assert_eq!(args("/e", "/g"), paths(&outside));
    }

    /// The folder is emptied of an earlier ship's files; nothing beside it is touched.
    #[test]
    fn a_folder_is_laid_out_afresh_and_nothing_beside_it_is_touched() {
        let dir = scratch("lay-out");
        let (out, symbols) = folders(&dir, "shards-symbols");
        let beside = folders(&dir, "shards").1.join("kept");
        assert_ne!(symbols, out);
        fs::create_dir_all(out.join("Old.app")).expect("a directory");
        fs::write(out.join("Old.app/left"), b"left").expect("written");
        fs::create_dir_all(beside.parent().expect("a parent")).expect("a directory");
        fs::write(&beside, b"kept").expect("written");
        let exe = dir.join("gg-shards");
        fs::write(&exe, b"executable").expect("written");
        let files = [
            (
                "A.app/Contents/MacOS/gg-shards".to_owned(),
                Content::Copy(exe.clone()),
            ),
            (
                "A.app/Contents/Info.plist".to_owned(),
                Content::Bytes(b"plist".to_vec()),
            ),
        ];
        let laid = lay_out(&out, &files);
        let read = |path: &str| fs::read(at(&out, path)).ok();
        let (copied, written) = (read(&files[0].0), read(&files[1].0));
        let (left, kept) = (out.join("Old.app").exists(), fs::read(&beside).ok());
        let refused = lay_out(&out, &[("x".to_owned(), Content::Copy(dir.join("gone")))]);
        let _ = fs::remove_dir_all(&dir);
        let want = json!([
            {"path": "A.app/Contents/MacOS/gg-shards", "bytes": 10},
            {"path": "A.app/Contents/Info.plist", "bytes": 5},
        ]);
        assert_eq!(laid.map(Value::from), Ok(want));
        assert_eq!(copied.as_deref(), Some(&b"executable"[..]));
        assert_eq!(written.as_deref(), Some(&b"plist"[..]));
        assert!(!left);
        assert_eq!(kept.as_deref(), Some(&b"kept"[..]));
        let refused = refused.err().map(|failure| failure.code);
        assert_eq!(refused.as_deref(), Some(codes::GG_SHIP.as_str()));
    }
}
