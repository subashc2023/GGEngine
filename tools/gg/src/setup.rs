//! `gg setup`: installs what the engine's builds and runs need, for the user, without admin rights.
//!
//! | What | Release | Where it goes |
//! |---|---|---|
//! | slangc | Slang's that CI pins: the slangc action's `SLANG`, checked against its digest | The tools folder |
//! | The Vulkan SDK, on macOS: the loader, KosmicKrisp and the validation layer | ship.yml's `SDK`, checked against its `DIGEST` | The tools folder, without the SDK's system-wide install |
//! | dx, for patches on Linux and Windows | The workspace's subsecond | `cargo install` |
//! | cargo-about, for `gg ship`'s notices | [`ship::CARGO_ABOUT`] | `cargo install` |
//! | The Craft apps' command-line tools, for `gg art craft`, on macOS | gg-art's [`craft::APPS`], checked against their digests | The tools folder's `craft` |
//! | Blender, for `gg art`'s workers | 5.3 or later | Found, not installed: the user installs it |
//!
//! - The tools folder ([`tools_dir`]) holds each release in a folder named by it. One already there
//!   is kept, so setup runs again cheaply.
//! - `env.sh` in the tools folder sets the variables that builds and runs find them by. A shell's
//!   profile sources it. `env.ps1` does the same for PowerShell. Both are written once slangc and
//!   the SDK are in, before dx and cargo-about, which builds and runs don't need.
//! - dx, cargo-about and the Craft apps' tools are optional: one that fails is said and skipped,
//!   and setup goes on.
//! - storytold ships the Craft apps' tools for macOS only. Elsewhere setup says how to name one
//!   built there (`GG_PHOTOCRAFT` and the like).
//! - On Linux and Windows the Vulkan loader and driver come with the GPU's driver. The validation
//!   layer comes from the distribution on Linux and from LunarG's SDK on Windows. Setup says so,
//!   because installing them takes admin rights.
//! - Blender is a large app the user installs. Setup only says where it found one, or that it
//!   found none, which leaves `gg art` alone unusable.
//! - On Linux, dx's build needs OpenSSL: setup skips dx where pkg-config finds no OpenSSL, naming
//!   the packages to install. On macOS gg builds patchable executables and patches itself, so setup
//!   installs dx there only when `GG_DX_PATCHES=1`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gg_api::Failure;
use gg_art::craft::{self, App};
use serde_json::json;

use crate::codes;
use crate::fetch::{curl, sha256};
use crate::{build, dx, ship};

/// CI's slangc action, the home of Slang's release and its digests.
const SLANG_ACTION: &str = include_str!("../../../.github/actions/slangc/action.yml");
/// The shipping workflow, the home of the macOS Vulkan SDK's release and digest.
const SHIP_WORKFLOW: &str = include_str!("../../../.github/workflows/ship.yml");
/// The workspace's manifest, which pins subsecond's release, and so dx's.
const WORKSPACE: &str = include_str!("../../../Cargo.toml");

/// A download pinned to its SHA-256.
#[derive(Debug, PartialEq, Eq)]
struct Pinned {
    release: String,
    url: String,
    /// Lowercase hex.
    sha256: String,
}

/// Installs each tool, printing a JSON line for each, then one naming the env files and what to
/// do next.
///
/// A tool's line has `installed` or `kept`, or for an optional tool `failed` with the failure's
/// `code` and `why`. Off macOS, each Craft app's line is `unavailable`, with `why`. On Linux and Windows a `vulkan` line says what to install by hand. A
/// `blender` line says where `gg art` finds Blender, if anywhere.
///
/// Fails with:
/// - `gg.setup`: slangc or the SDK can't be fetched, checked, unpacked or installed, the user's
///   folders can't be found, or the env files can't be written. Setup stops there.
/// - `gg.fetch` and `gg.no_curl`, as `gg fetch` does, for slangc or the SDK.
/// - `gg.setup`, after the last line, if an optional tool failed. The env files are written.
pub(crate) fn setup() -> Result<(), Failure> {
    let tools = tools_dir()?;
    fs::create_dir_all(&tools).map_err(|error| {
        failed(format!(
            "can't make the tools folder {}: {error}",
            tools.display()
        ))
    })?;
    let mut env = vec![("SLANGC", slang(&tools)?)];
    if cfg!(target_os = "macos") {
        env.extend(vulkan_sdk(&tools)?);
    } else {
        crate::print(&vulkan_note().to_string());
    }
    // Before the optional tools, so that one failing keeps what builds and runs need.
    let (sh, ps1) = write_env(&tools, &env)?;
    let mut optional = Vec::new();
    if !dx::own_patches() {
        optional.push((
            "dx",
            subsecond(WORKSPACE).unwrap_or("?"),
            install_dx(&tools),
        ));
    }
    optional.push((
        "cargo_about",
        ship::CARGO_ABOUT,
        install_cargo_about(&tools),
    ));
    let mut skipped = Vec::new();
    for (tool, release, installed) in optional {
        if installed.is_err() {
            skipped.push(tool);
        }
        crate::print(&tool_line(tool, release, installed).to_string());
    }
    for app in &craft::APPS {
        if !cfg!(target_os = "macos") {
            crate::print(&craft_note(app).to_string());
            continue;
        }
        let installed = install_craft(&tools, app);
        if installed.is_err() {
            skipped.push(app.name);
        }
        crate::print(&tool_line(app.name, app.version, installed).to_string());
    }
    crate::print(&blender_line().to_string());
    let next = if cfg!(windows) {
        format!(
            "add `. \"{}\"` to your PowerShell profile ($PROFILE), then open a new shell",
            ps1.display()
        )
    } else {
        format!(
            "add `. \"{}\"` to your shell's profile (~/.zshenv, ~/.bashrc), then open a new shell",
            sh.display()
        )
    };
    crate::print(&json!({"setup": tools, "env": sh, "env_ps1": ps1, "next": next}).to_string());
    if skipped.is_empty() {
        return Ok(());
    }
    Err(failed(format!(
        "not installed: {}, as the lines above say. The env files are written, and builds and \
         runs work without these tools",
        skipped.join(" and ")
    )))
}

/// An optional tool's JSON line: `state` is what `installed` gives, or `failed` with its `code` and
/// `why`.
fn tool_line(tool: &str, release: &str, installed: Result<&str, Failure>) -> serde_json::Value {
    match installed {
        Ok(state) => json!({tool: release, "state": state}),
        Err(failure) => json!({
            tool: release,
            "state": "failed",
            "code": failure.code,
            "why": failure.message,
        }),
    }
}

/// Where `gg art` finds Blender: `state` `found`, with its path and version, or `missing`, with its
/// failure's `code` and `why`.
fn blender_line() -> serde_json::Value {
    match gg_art::blender::Blender::find() {
        Ok(blender) => json!({
            "blender": blender.version_text(),
            "path": blender.path,
            "state": "found",
        }),
        Err(failure) => json!({
            "blender": null,
            "state": "missing",
            "code": failure.code,
            "why": failure.message,
        }),
    }
}

fn failed(message: String) -> Failure {
    Failure::new(codes::GG_SETUP, message)
}

/// The folder setup installs into, beside the engine's per-user folders (gg-engine's `dirs`).
///
/// - Windows: `%LOCALAPPDATA%\GGEngine\tools`.
/// - macOS: `~/Library/Application Support/GGEngine/tools`.
/// - Elsewhere: `$XDG_DATA_HOME/ggengine/tools`, by default `~/.local/share/ggengine/tools`.
///
/// Fails with `gg.setup` if the variables it's made from are unset.
fn tools_dir() -> Result<PathBuf, Failure> {
    tools_in(std::env::consts::OS, &|name| std::env::var_os(name)).ok_or_else(|| {
        failed(
            "can't tell the user's folders: HOME, or LOCALAPPDATA on Windows, is unset".to_owned(),
        )
    })
}

fn tools_in(os: &str, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let path = |name: &str| {
        let value = PathBuf::from(var(name)?);
        value.is_absolute().then_some(value)
    };
    let base = match os {
        "windows" => path("LOCALAPPDATA")?.join("GGEngine"),
        "macos" => path("HOME")?.join("Library/Application Support/GGEngine"),
        _ => (path("XDG_DATA_HOME"))
            .or_else(|| Some(path("HOME")?.join(".local/share")))?
            .join("ggengine"),
    };
    Some(base.join("tools"))
}

/// CI's name for `os` on `arch`, as [`std::env::consts`] give them: the slangc action's case.
fn runner(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("linux", "x86_64") => "Linux-X64",
        ("linux", "aarch64") => "Linux-ARM64",
        ("windows", "x86_64") => "Windows-X64",
        ("windows", "aarch64") => "Windows-ARM64",
        ("macos", "aarch64") => "macOS-ARM64",
        _ => return None,
    })
}

/// The value after `key` on the first line that starts with it, trimmed and unquoted.
fn value<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    let line = text
        .lines()
        .find_map(|line| line.trim().strip_prefix(key))?;
    Some(line.trim().trim_matches('"'))
}

/// The Slang release `action` pins, as `runner`'s archive: `None` where the action lists none.
///
/// The action's case gives each runner's archive on one line (`macOS-ARM64) asset=macos-aarch64`)
/// and its digest on the next (`digest=…`).
fn slang_pin(action: &str, runner: &str) -> Option<Pinned> {
    let release = value(action, "SLANG:")?.to_owned();
    let mut lines = action.lines().map(str::trim);
    let asset = lines.find_map(|line| line.strip_prefix(runner)?.strip_prefix(") asset="))?;
    let digest = lines.next()?.strip_prefix("digest=")?;
    let sha256 = digest.trim_end_matches(";;").trim().to_owned();
    let archive = format!("slang-{release}-{asset}.tar.gz");
    let url =
        format!("https://github.com/shader-slang/slang/releases/download/v{release}/{archive}");
    Some(Pinned {
        release,
        url,
        sha256,
    })
}

/// The macOS Vulkan SDK `workflow` (ship.yml) pins.
fn sdk_pin(workflow: &str) -> Option<Pinned> {
    let release = value(workflow, "SDK:")?.to_owned();
    let sha256 = value(workflow, "DIGEST:")?.to_owned();
    let url =
        format!("https://sdk.lunarg.com/sdk/download/{release}/mac/vulkansdk-macos-{release}.zip");
    Some(Pinned {
        release,
        url,
        sha256,
    })
}

/// The subsecond release `manifest` (the workspace's) pins exactly: `0.7.2` for `"=0.7.2"`.
fn subsecond(manifest: &str) -> Option<&str> {
    Some(value(manifest, "subsecond =")?.trim_start_matches('='))
}

/// Fetches `pin` into `to`, through `<to>.part`, checking its SHA-256.
///
/// Fails like [`curl`], and with `gg.setup` for a download that can't be read or moved, or whose
/// SHA-256 isn't the pin's. That download is removed.
fn fetch(pin: &Pinned, to: &Path) -> Result<(), Failure> {
    let part = to.with_added_extension("part");
    curl(&pin.url, &part)?;
    let data = fs::read(&part)
        .map_err(|error| failed(format!("can't read {}: {error}", part.display())))?;
    let got = sha256(&data);
    if got != pin.sha256 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a file left behind is harmless"
        )]
        let _ = fs::remove_file(&part);
        return Err(failed(format!(
            "{}'s SHA-256 is {got}, not {}, as pinned",
            pin.url, pin.sha256
        )));
    }
    fs::rename(&part, to).map_err(|error| failed(format!("can't move {}: {error}", to.display())))
}

/// Runs `command`, failing with `gg.setup` and `what` if it doesn't start or fails.
///
/// Its stdout goes to gg's stderr, so gg's stdout stays JSON lines.
fn run(command: &mut Command, what: &str) -> Result<(), Failure> {
    let status = (command.stdin(Stdio::null()))
        .stdout(std::io::stderr())
        .status()
        .map_err(|error| failed(format!("{what} doesn't start: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(failed(format!("{what} failed ({status})")))
    }
}

/// Makes `dir` empty, removing what a failed install left.
fn emptied(dir: &Path) -> Result<(), Failure> {
    if dir.exists() {
        fs::remove_dir_all(dir)
            .map_err(|error| failed(format!("can't remove {}: {error}", dir.display())))?;
    }
    fs::create_dir_all(dir)
        .map_err(|error| failed(format!("can't make {}: {error}", dir.display())))
}

/// Whether slangc at `exe` is `release`: it prints `2026.20`, or `2026.17-25-gc7954ebd1` for a
/// build after a release.
fn slangc_is(exe: &Path, release: &str) -> bool {
    let Ok(output) = Command::new(exe).arg("-version").output() else {
        return false;
    };
    let printed = String::from_utf8_lossy(&output.stderr);
    (printed.trim().strip_prefix(release))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.']))
}

/// Installs the Slang release CI pins into `tools`, returning slangc's path.
fn slang(tools: &Path) -> Result<PathBuf, Failure> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let pin = runner(os, arch)
        .and_then(|runner| slang_pin(SLANG_ACTION, runner))
        .ok_or_else(|| {
            failed(format!(
                "Slang's release has no build for {os} on {arch} that CI pins: install slangc \
                 and set SLANGC to its path"
            ))
        })?;
    let dir = tools.join(format!("slang-{}", pin.release));
    let exe = dir.join("bin").join(if cfg!(windows) {
        "slangc.exe"
    } else {
        "slangc"
    });
    let line = |state: &str| json!({"slangc": exe, "release": pin.release, "state": state});
    if slangc_is(&exe, &pin.release) {
        crate::print(&line("kept").to_string());
        return Ok(exe);
    }
    emptied(&dir)?;
    let archive = tools.join(format!("slang-{}.tar.gz", pin.release));
    fetch(&pin, &archive)?;
    let unpacked = run(
        Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&dir),
        "tar, unpacking Slang,",
    );
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a file left behind is harmless"
    )]
    let _ = fs::remove_file(&archive);
    unpacked?;
    if !slangc_is(&exe, &pin.release) {
        return Err(failed(format!(
            "{} doesn't run as Slang {} once unpacked",
            exe.display(),
            pin.release
        )));
    }
    crate::print(&line("installed").to_string());
    Ok(exe)
}

/// Installs the Vulkan SDK ship.yml pins into `tools`, without its system-wide install, returning
/// the variables that the loader and builds find it by.
///
/// `VK_DRIVER_FILES` names KosmicKrisp alone, so the loader never picks the SDK's MoltenVK.
fn vulkan_sdk(tools: &Path) -> Result<Vec<(&'static str, PathBuf)>, Failure> {
    let pin = sdk_pin(SHIP_WORKFLOW)
        .ok_or_else(|| failed("ship.yml pins no Vulkan SDK (`SDK` and `DIGEST`)".to_owned()))?;
    let root = tools.join(format!("vulkan-sdk-{}", pin.release));
    let sdk = root.join("macOS");
    let vulkan = sdk.join("share/vulkan");
    let env = vec![
        ("VULKAN_SDK", sdk.clone()),
        (
            "VK_DRIVER_FILES",
            vulkan.join("icd.d/libkosmickrisp_icd.json"),
        ),
        ("VK_ADD_LAYER_PATH", vulkan.join("explicit_layer.d")),
    ];
    let whole = sdk.join("lib/libvulkan.1.dylib").is_file()
        && env.iter().skip(1).all(|(_, path)| path.exists());
    let line = |state: &str| json!({"vulkan_sdk": sdk, "release": pin.release, "state": state});
    if whole {
        crate::print(&line("kept").to_string());
        return Ok(env);
    }
    let unzipped = tools.join(format!("vulkan-sdk-{}-installer", pin.release));
    emptied(&unzipped)?;
    let zip = tools.join(format!("vulkansdk-macos-{}.zip", pin.release));
    fetch(&pin, &zip)?;
    let installed = run(
        Command::new("unzip")
            .arg("-q")
            .arg(&zip)
            .arg("-d")
            .arg(&unzipped),
        "unzip, unpacking the Vulkan SDK,",
    )
    .and_then(|()| {
        if root.exists() {
            fs::remove_dir_all(&root)
                .map_err(|error| failed(format!("can't remove {}: {error}", root.display())))?;
        }
        let name = format!("vulkansdk-macOS-{}", pin.release);
        let installer = (unzipped.join(format!("{name}.app")))
            .join("Contents/MacOS")
            .join(&name);
        run(
            Command::new(installer)
                .arg("--root")
                .arg(&root)
                .args(["--accept-licenses", "--default-answer", "--confirm-command"])
                .args(["install", "copy_only=1"]),
            "the Vulkan SDK's installer",
        )
    });
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a file left behind is harmless"
    )]
    let _ = fs::remove_file(&zip);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a file left behind is harmless"
    )]
    let _ = fs::remove_dir_all(&unzipped);
    installed?;
    crate::print(&line("installed").to_string());
    Ok(env)
}

/// Whether the Craft app's tool at `exe` is `app`'s release: it prints `photocraft-cli 0.23.1`,
/// perhaps followed by its commit and date.
fn craft_is(exe: &Path, app: &App) -> bool {
    let Ok(output) = (Command::new(exe).arg("--version"))
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    let printed = String::from_utf8_lossy(&output.stdout);
    let release = format!("{}-cli {}", app.name, app.version);
    (printed.trim().strip_prefix(&release))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// Installs `app`'s command-line tool into `tools`, in the folder where gg-art's sessions find it.
///
/// The archive holds the tool at its top or in one folder, which becomes the app's folder.
fn install_craft(tools: &Path, app: &App) -> Result<&'static str, Failure> {
    let dir = tools.join(app.folder());
    let exe = dir.join(app.exe());
    if craft_is(&exe, app) {
        return Ok("kept");
    }
    let pin = Pinned {
        release: app.version.to_owned(),
        url: app.macos_url(),
        sha256: app.macos_sha256.to_owned(),
    };
    let unzipped = dir.with_added_extension("part");
    emptied(&unzipped)?;
    let zip = dir.with_added_extension("zip");
    let installed = fetch(&pin, &zip)
        .and_then(|()| {
            let what = format!("unzip, unpacking {}'s command-line tool,", app.name);
            run(
                Command::new("unzip")
                    .arg("-q")
                    .arg(&zip)
                    .arg("-d")
                    .arg(&unzipped),
                &what,
            )
        })
        .and_then(|()| {
            let top = if unzipped.join(app.exe()).is_file() {
                unzipped.clone()
            } else {
                (fs::read_dir(&unzipped).into_iter().flatten().flatten())
                    .map(|entry| entry.path())
                    .find(|folder| folder.join(app.exe()).is_file())
                    .ok_or_else(|| failed(format!("{} holds no {}", pin.url, app.exe())))?
            };
            if dir.exists() {
                fs::remove_dir_all(&dir)
                    .map_err(|error| failed(format!("can't remove {}: {error}", dir.display())))?;
            }
            fs::rename(&top, &dir)
                .map_err(|error| failed(format!("can't move {}: {error}", dir.display())))
        });
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a file left behind is harmless"
    )]
    let _ = fs::remove_file(&zip);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a file left behind is harmless"
    )]
    let _ = fs::remove_dir_all(&unzipped);
    installed?;
    if !craft_is(&exe, app) {
        return Err(failed(format!(
            "{} doesn't run as {} {} once unpacked",
            exe.display(),
            app.name,
            app.version
        )));
    }
    Ok("installed")
}

/// Why a Craft app isn't installed off macOS, and how `gg art` finds one built there.
fn craft_note(app: &App) -> serde_json::Value {
    json!({
        app.name: app.version,
        "state": "unavailable",
        "why": format!(
            "storytold ships {}'s command-line tool for macOS only: build it and set {} to its path",
            app.name,
            app.variable()
        ),
    })
}

/// What to install by hand for Vulkan on Linux and Windows, which takes admin rights.
fn vulkan_note() -> serde_json::Value {
    let install = if cfg!(windows) {
        "install LunarG's Vulkan SDK (https://vulkan.lunarg.com/sdk/home) for the validation \
         layer; the GPU's driver gives the loader and Vulkan 1.4"
    } else {
        "install a Vulkan 1.4 driver, the loader and the validation layer, and the build's \
         libraries; on Debian or Ubuntu: `sudo apt-get install libvulkan1 mesa-vulkan-drivers \
         vulkan-validationlayers pkgconf libudev-dev libasound2-dev libssl-dev`"
    };
    json!({"vulkan": "by hand", "install": install})
}

/// Installs dx of the workspace's subsecond release, unless it's on the PATH, returning `kept` or
/// `installed`.
///
/// It builds in `tools`, outside the workspace, so the workspace's cargo config doesn't apply.
///
/// Fails with `gg.setup` where dx's build can't find OpenSSL or fails, and with `gg.no_dx` and
/// `gg.dx_version` if dx still isn't subsecond's release once installed.
fn install_dx(tools: &Path) -> Result<&'static str, Failure> {
    let release = subsecond(WORKSPACE)
        .ok_or_else(|| failed("the workspace's Cargo.toml pins no subsecond release".to_owned()))?;
    if dx::check(release).is_ok() {
        return Ok("kept");
    }
    if cfg!(target_os = "macos") {
        openssl()?;
    } else if cfg!(target_os = "linux") {
        linux_openssl()?;
    }
    run(
        build::cargo(Some(tools))
            .args(["install", "dioxus-cli", "--locked", "--version"])
            .arg(release),
        "`cargo install dioxus-cli`",
    )?;
    dx::check(release)?;
    Ok("installed")
}

/// Checks that pkg-config finds OpenSSL, which dx's build links, before a long build that would
/// fail without it.
///
/// Fails with `gg.setup` naming Debian's packages if pkg-config doesn't run or finds none.
fn linux_openssl() -> Result<(), Failure> {
    let found = Command::new("pkg-config")
        .args(["--exists", "openssl"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if found.is_ok_and(|status| status.success()) {
        return Ok(());
    }
    Err(failed(
        "dx's build needs OpenSSL's headers, which pkg-config doesn't find: on Debian or Ubuntu, \
         `sudo apt-get install pkgconf libssl-dev`, then run setup again"
            .to_owned(),
    ))
}

/// Installs Homebrew's `openssl@3` unless it's there, because dx's build links OpenSSL.
///
/// Fails with `gg.setup` if it's missing and Homebrew doesn't run.
fn openssl() -> Result<(), Failure> {
    let there = Command::new("brew")
        .args(["--prefix", "--installed", "openssl@3"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match there {
        Ok(status) if status.success() => Ok(()),
        Ok(_) => run(
            Command::new("brew").args(["install", "openssl@3"]),
            "`brew install openssl@3`",
        ),
        Err(_) => Err(failed(
            "dx's build needs OpenSSL, which Homebrew installs (`brew install openssl@3`), and \
             Homebrew doesn't run: install Homebrew from https://brew.sh"
                .to_owned(),
        )),
    }
}

/// Installs cargo-about of [`ship::CARGO_ABOUT`]'s release, unless it's there, returning `kept` or
/// `installed`.
///
/// Fails with `gg.setup` if its install fails.
fn install_cargo_about(tools: &Path) -> Result<&'static str, Failure> {
    let release = ship::CARGO_ABOUT;
    let output = build::cargo(Some(tools))
        .args(["about", "--version"])
        .stderr(Stdio::null())
        .output();
    let said = output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    if said.is_ok_and(|said| said.split_whitespace().nth(1) == Some(release)) {
        return Ok("kept");
    }
    run(
        build::cargo(Some(tools))
            .args(["install", "--locked", "--features", "cli"])
            .arg(format!("cargo-about@{release}")),
        "`cargo install cargo-about`",
    )?;
    Ok("installed")
}

/// Writes `env.sh` and `env.ps1` into `tools`, setting `env`, and returns their paths.
fn write_env(tools: &Path, env: &[(&str, PathBuf)]) -> Result<(PathBuf, PathBuf), Failure> {
    let (sh, ps1) = env_texts(env)?;
    let paths = (tools.join("env.sh"), tools.join("env.ps1"));
    for (path, text) in [(&paths.0, sh), (&paths.1, ps1)] {
        fs::write(path, text)
            .map_err(|error| failed(format!("can't write {}: {error}", path.display())))?;
    }
    Ok(paths)
}

/// `env.sh`'s and `env.ps1`'s texts, setting `env`.
///
/// Fails with `gg.setup` for a path that isn't UTF-8 or holds a quote, which the files can't
/// quote.
fn env_texts(env: &[(&str, PathBuf)]) -> Result<(String, String), Failure> {
    let header = "# Written by `gg setup`: the tools GGEngine's builds and runs use. Source it in \
                  your shell's profile.\n";
    let (mut sh, mut ps1) = (header.to_owned(), header.to_owned());
    for (name, path) in env {
        let value = path
            .to_str()
            .filter(|value| !value.contains(['"', '\'', '$', '`']))
            .ok_or_else(|| {
                failed(format!(
                    "{} can't go in an env file: it isn't UTF-8, or holds a quote, `$` or `` ` ``",
                    path.display()
                ))
            })?;
        sh.push_str(&format!("export {name}=\"{value}\"\n"));
        ps1.push_str(&format!("$env:{name} = '{value}'\n"));
    }
    Ok((sh, ps1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runner_ci_builds_on_has_a_pinned_slang() {
        let platforms = [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("macos", "aarch64"),
        ];
        for (os, arch) in platforms {
            let runner = runner(os, arch).expect("a runner");
            let pin = slang_pin(SLANG_ACTION, runner).expect(runner);
            assert!(pin.release.starts_with("20"), "{pin:?}");
            assert_eq!(pin.sha256.len(), 64, "{pin:?}");
            assert!(pin.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
            assert!(pin.url.ends_with(".tar.gz"), "{pin:?}");
        }
        assert_eq!(runner("macos", "x86_64"), None);
    }

    #[test]
    fn slang_pins_read_the_actions_case() {
        let action = "\
        case \"$RUNNER_OS-$RUNNER_ARCH\" in
          Linux-X64) asset=linux-x86_64-glibc-2.28
            digest=aaaa ;;
          macOS-ARM64) asset=macos-aarch64
            digest=bbbb ;;
        esac
      env:
        SLANG: \"2026.20\"
";
        let pin = slang_pin(action, "macOS-ARM64").expect("a pin");
        assert_eq!(
            pin,
            Pinned {
                release: "2026.20".to_owned(),
                url: "https://github.com/shader-slang/slang/releases/download/v2026.20/\
                      slang-2026.20-macos-aarch64.tar.gz"
                    .to_owned(),
                sha256: "bbbb".to_owned(),
            }
        );
        assert_eq!(slang_pin(action, "Windows-X64"), None);
    }

    #[test]
    fn the_sdk_and_dx_pins_read_their_homes() {
        let sdk = sdk_pin(SHIP_WORKFLOW).expect("ship.yml's SDK");
        assert!(sdk.release.starts_with("1.4."), "{sdk:?}");
        assert_eq!(sdk.sha256.len(), 64);
        assert!(
            sdk.url
                .ends_with(&format!("vulkansdk-macos-{}.zip", sdk.release))
        );
        let release = subsecond(WORKSPACE).expect("subsecond's release");
        assert!(release.starts_with("0."), "{release}");
        assert_eq!(subsecond("subsecond = \"=0.7.2\""), Some("0.7.2"));
    }

    #[test]
    fn tools_go_beside_the_engines_per_user_folders() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                (pairs.iter())
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            }
        };
        let local = env(&[("LOCALAPPDATA", r"C:\Users\Ada\AppData\Local")]);
        let home = env(&[("HOME", "/home/ada")]);
        let xdg = env(&[("HOME", "/home/ada"), ("XDG_DATA_HOME", "/data")]);
        let relative = env(&[("HOME", "/home/ada"), ("XDG_DATA_HOME", "data")]);
        if cfg!(windows) {
            assert_eq!(
                tools_in("windows", &local),
                Some(PathBuf::from(r"C:\Users\Ada\AppData\Local\GGEngine\tools"))
            );
        } else {
            let at = |path: &str| Some(PathBuf::from(path));
            let macos = "/home/ada/Library/Application Support/GGEngine/tools";
            assert_eq!(tools_in("macos", &home), at(macos));
            assert_eq!(
                tools_in("linux", &home),
                at("/home/ada/.local/share/ggengine/tools")
            );
            assert_eq!(tools_in("linux", &xdg), at("/data/ggengine/tools"));
            assert_eq!(
                tools_in("linux", &relative),
                at("/home/ada/.local/share/ggengine/tools")
            );
        }
        assert_eq!(tools_in("windows", &home), None);
        assert_eq!(tools_in("linux", &local), None);
    }

    /// An optional tool that fails says so in its line, with the failure's code and why, so setup
    /// can go on to the next.
    #[test]
    fn an_optional_tools_line_says_what_became_of_it() {
        assert_eq!(
            tool_line("dx", "0.7.2", Ok("kept")),
            json!({"dx": "0.7.2", "state": "kept"})
        );
        let failure = Failure::new(codes::GG_SETUP, "Homebrew doesn't run");
        assert_eq!(
            tool_line("dx", "0.7.2", Err(failure)),
            json!({
                "dx": "0.7.2",
                "state": "failed",
                "code": codes::GG_SETUP.as_str(),
                "why": "Homebrew doesn't run",
            })
        );
    }

    #[test]
    fn env_files_set_each_variable_and_refuse_what_they_cant_quote() {
        let env = [
            ("SLANGC", PathBuf::from("/a b/slangc")),
            ("VULKAN_SDK", PathBuf::from("/sdk/macOS")),
        ];
        let (sh, ps1) = env_texts(&env).expect("texts");
        assert!(sh.ends_with("export SLANGC=\"/a b/slangc\"\nexport VULKAN_SDK=\"/sdk/macOS\"\n"));
        assert!(ps1.ends_with("$env:SLANGC = '/a b/slangc'\n$env:VULKAN_SDK = '/sdk/macOS'\n"));
        for bad in ["/a\"b", "/a'b", "/a$b", "/a`b"] {
            let failure = env_texts(&[("SLANGC", PathBuf::from(bad))]).expect_err(bad);
            assert_eq!(failure.code, codes::GG_SETUP.as_str());
        }
    }

    /// Every version pinned with `{tool}@<version>` in `workflow`.
    fn tool_pins<'a>(workflow: &'a str, tool: &str) -> Vec<&'a str> {
        let prefix = format!("{tool}@");
        workflow
            .match_indices(&prefix)
            .map(|(at, _)| {
                let rest = &workflow[at + prefix.len()..];
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')))
                    .unwrap_or(rest.len());
                &rest[..end]
            })
            .collect()
    }

    /// Tool releases pinned in the workflows stay in lockstep with Cargo.toml and `gg`.
    #[test]
    fn workflow_tool_pins_stay_in_lockstep() {
        const CI_WORKFLOW: &str = include_str!("../../../.github/workflows/ci.yml");
        const ADVISORIES_WORKFLOW: &str = include_str!("../../../.github/workflows/advisories.yml");

        assert_eq!(
            tool_pins(
                "tool: cargo-about@0.9.2\r\ntool: cargo-about@0.9.3 # drift\n",
                "cargo-about"
            ),
            ["0.9.2", "0.9.3"]
        );

        let about = ship::CARGO_ABOUT;
        for (name, workflow) in [("ci.yml", CI_WORKFLOW), ("ship.yml", SHIP_WORKFLOW)] {
            let pins = tool_pins(workflow, "cargo-about");
            assert!(
                !pins.is_empty() && pins.iter().all(|&ver| ver == about),
                "{name} pins cargo-about {pins:?}, expected only {about}"
            );
        }

        let dx = subsecond(WORKSPACE).expect("subsecond's release");
        let dx_pins = tool_pins(CI_WORKFLOW, "dioxus-cli");
        assert!(
            !dx_pins.is_empty() && dx_pins.iter().all(|&ver| ver == dx),
            "ci.yml pins dioxus-cli {dx_pins:?}, expected only {dx}"
        );

        let ci_deny = tool_pins(CI_WORKFLOW, "cargo-deny");
        let advisories_deny = tool_pins(ADVISORIES_WORKFLOW, "cargo-deny");
        assert!(!ci_deny.is_empty(), "ci.yml pins no cargo-deny release");
        assert!(
            !advisories_deny.is_empty(),
            "advisories.yml pins no cargo-deny release"
        );
        let deny = ci_deny[0];
        assert!(!deny.is_empty(), "ci.yml pins an empty cargo-deny release");
        assert!(
            ci_deny.iter().all(|&ver| ver == deny),
            "ci.yml pins conflicting cargo-deny releases: {ci_deny:?}"
        );
        assert!(
            advisories_deny.iter().all(|&ver| ver == deny),
            "advisories.yml pins {advisories_deny:?}, not ci.yml's cargo-deny@{deny}"
        );
    }
}
