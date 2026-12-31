//! A game's project manifest, `project.ron`, beside its crate's `Cargo.toml`.
//!
//! Tools find the game from where they run by the manifest. The game's development build reads its
//! asset root and start scene from it.

use std::fmt::Write as _;
use std::fs;
use std::net::Ipv6Addr;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::Failure;
use crate::codes;

/// The directories at a package's root that no build of it reads.
///
/// `gg run`'s watcher and the asset [`scan`](crate::asset::scan) skip them there.
pub const UNBUILT: [&str; 4] = ["target", "tests", "benches", "examples"];

/// A game's project, as its manifest gives it. See ARCHITECTURE.md's Project state.
///
/// Its paths are relative to the manifest's directory, `/` between parts.
///
/// Its text is canonical. [`text`](Self::text) writes it a part to a line. Only `gg new` writes a
/// manifest, and tools never rewrite it. Every string is printable ASCII without `"` or `\`, so no
/// string needs an escape.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// The game's package, which `gg run` and `gg check` build inside the project.
    pub game: String,
    /// What tells the game from every other: the studio's domain turned round, then the game, such
    /// as `com.studio.game`.
    ///
    /// It names the folders that hold a player's saves, settings and mods (gg-engine's
    /// `App::identifier`), and the macOS bundle. So a game keeps it once it has players, who would
    /// otherwise start over. The game's package holds it for builds without `dev`. `gg new` writes
    /// a [`PLACEHOLDER`](Self::PLACEHOLDER). `None`, left out of the manifest, for the game's name
    /// among GGEngine's.
    #[serde(default)]
    pub identifier: Option<String>,
    /// The directory the game names its assets' files from; see `App::root`. `.` for the
    /// manifest's own directory.
    pub assets: String,
    /// The folders inside `assets` holding the game's scenes.
    pub scenes: Vec<String>,
    /// The scene the game starts in, a `.ron` file in a scenes folder.
    pub start: String,
    /// The look of the game's UIs, a `.theme` file by its path from `assets`, such as
    /// `ui/night.theme`.
    ///
    /// It lies over the engine's own theme, from before any layer loads a UI. The game's package
    /// names it too, for builds without `dev`. `None`, left out of the manifest, for the engine's
    /// own look.
    #[serde(default)]
    pub theme: Option<String>,
    /// Fonts that draw what a text's own font lacks, first to last, before the engine's, as
    /// `.ttf`, `.otf` or `.font` files by their paths from `assets`, such as
    /// `fonts/NotoSansJP-Regular.otf`.
    ///
    /// The engine's own fall back to Noto Sans Arabic and Hebrew, then the icons. A game writing
    /// Chinese, Japanese or Korean names a font of those here. The game's package names them too,
    /// for builds without `dev`. At most [`MOST_FALLBACK_FONTS`](Self::MOST_FALLBACK_FONTS);
    /// empty, left out of the manifest, by default.
    #[serde(default)]
    pub fallback_fonts: Vec<String>,
    /// The relay the game's own sessions meet through, such as `tls://relay.example.com:7800`.
    ///
    /// `tls://` requires TLS 1.3 for registration. The client checks the relay's certificate
    /// against the system's trusted roots. A bare `host:port` registers in plain text.
    ///
    /// A build given `--relay` uses that relay instead. The game's package holds this one for
    /// builds without `dev`. `None`, left out of the manifest, for no relay.
    #[serde(default)]
    pub relay: Option<String>,
    /// The game's icon, a 256 by 256 PNG, by its path from the manifest's directory, such as
    /// `icon.png`.
    ///
    /// It's the icon of the Windows executable, of the window (gg-api's `build`) and of a macOS
    /// bundle. `None`, left out of the manifest, for no icon. The game's package doesn't hold it.
    #[serde(default)]
    pub icon: Option<String>,
    /// Images that the game's code or its mods load as textures, as files or folders by their
    /// paths from `assets`, such as `models/sponza`.
    ///
    /// The cooker keeps each in the package as a texture. Without this, it leaves out an image that
    /// a model names and no scene, prefab, UI or script of the package names: the cooked model
    /// holds that image. The cooker reads no mod, because mods are the player's. So a game lists
    /// here its models' images that its mods may name. Empty, left out of the manifest, by
    /// default.
    #[serde(default)]
    pub textures: Vec<String>,
}

impl Project {
    /// The manifest's file name.
    pub const FILE: &str = "project.ron";

    /// What a new game's `identifier` starts with, before its name. `gg ship` refuses it.
    pub const PLACEHOLDER: &str = "com.example.";

    /// The most fonts [`fallback_fonts`](Self::fallback_fonts) may name.
    ///
    /// gg-engine's font module keeps a text's faces in an array this long, and more.
    pub const MOST_FALLBACK_FONTS: usize = 8;

    /// Reads a manifest's text, and checks it like [`check`](Self::check).
    ///
    /// Fails with `project.bad` for text that isn't a project's, such as text with an unknown
    /// field or a missing one. The message starts with the line and column where ron stopped. Also
    /// fails as `check` fails.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let project: Self = ron::from_str(text).map_err(|error| {
            let at = error.span.end;
            let message = format!("{}:{}: {}", at.line, at.col, error.code);
            Failure::new(codes::PROJECT_BAD, message)
        })?;
        project.check()?;
        Ok(project)
    }

    /// Reads the manifest in directory `dir`, like [`parse`](Self::parse).
    ///
    /// Fails with `project.read`, naming the file's path, if the file can't be read. Also fails as
    /// `parse` fails, with the path starting the message.
    pub fn read(dir: &Path) -> Result<Self, Failure> {
        let path = dir.join(Self::FILE);
        let text = fs::read_to_string(&path).map_err(|error| {
            let message = format!("can't read the project {}: {error}", path.display());
            Failure::new(codes::PROJECT_READ, message)
        })?;
        Self::parse(&text).map_err(|failure| {
            let message = format!("{}: {}", path.display(), failure.message);
            Failure::new(failure.code, message)
        })
    }

    /// Checks the project's fields:
    ///
    /// - `game`: a package's name as Cargo takes it, ASCII letters, digits, `-` and `_`, starting
    ///   with a letter or `_`. It's also a name a folder may have on every OS, not a Windows
    ///   device's, because `gg new` makes the game's folder of that name in the workspace, and
    ///   Cargo reads every member of the workspace;
    /// - `identifier`, if any: two parts or more of ASCII letters, digits and `-`, `.` between
    ///   them, as macOS takes a bundle's, at most 255 bytes, the first no Windows device's name;
    /// - each path relative, its parts named, neither `.` nor `..`, `/` between them, except that
    ///   `assets` may be `.`;
    /// - `scenes`: at least one folder, each once and inside `assets`. `start`: a `.ron` file in
    ///   one of them;
    /// - `theme`, if any: a relative path ending in `.theme`;
    /// - `fallback_fonts`: each a relative path ending in `.ttf`, `.otf` or `.font`, each once,
    ///   and at most [`MOST_FALLBACK_FONTS`](Self::MOST_FALLBACK_FONTS);
    /// - `relay`, if any: `tls://host:port` or `host:port`, its host letters, digits, `.` and
    ///   `-`, or an IPv6 address in brackets, and its port 1 to 65535;
    /// - `icon`, if any: a relative path ending in `.png`;
    /// - `textures`: each path relative, and each once;
    /// - every string printable ASCII without `"` or `\`.
    ///
    /// Fails with `project.bad`, naming the field.
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::PROJECT_BAD, message));
        let strings = [("game", &self.game), ("assets", &self.assets)].into_iter();
        let identifier = self.identifier.iter();
        let strings = strings.chain(identifier.map(|identifier| ("identifier", identifier)));
        let strings = strings.chain(self.scenes.iter().map(|scene| ("scenes", scene)));
        let strings = strings.chain([("start", &self.start)]);
        let strings = strings.chain(self.theme.iter().map(|theme| ("theme", theme)));
        let fallbacks = self.fallback_fonts.iter();
        let strings = strings.chain(fallbacks.map(|font| ("fallback_fonts", font)));
        let strings = strings.chain(self.relay.iter().map(|relay| ("relay", relay)));
        let strings = strings.chain(self.icon.iter().map(|icon| ("icon", icon)));
        let strings = strings.chain(self.textures.iter().map(|texture| ("textures", texture)));
        for (field, value) in strings {
            if let Some(c) =
                (value.chars()).find(|&c| !(' '..='~').contains(&c) || "\"\\".contains(c))
            {
                return bad(format!(
                    "`{field}` holds {c:?}, but its strings take printable ASCII alone, \
                     without `\"` or `\\`"
                ));
            }
        }
        let named = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let first = |c: char| c.is_ascii_alphabetic() || c == '_';
        if !(self.game.starts_with(first) && self.game.chars().all(named))
            || is_windows_device(&self.game)
        {
            return bad(format!(
                "`game` is `{}`, which isn't a package's name: ASCII letters, digits, `-` and `_`, \
                 starting with a letter or `_`, and not a name Windows keeps for a device, as \
                 `con` or `nul`",
                self.game
            ));
        }
        if let Some(identifier) = (self.identifier.as_deref()).filter(|&id| !is_identifier(id)) {
            return bad(format!(
                "`identifier` is `{identifier}`, which doesn't tell a game from every other as \
                 `com.studio.game` does: parts of ASCII letters, digits and `-`, with `.` between \
                 them"
            ));
        }
        if self.assets != "." {
            relative("assets", &self.assets)?;
        }
        if self.scenes.is_empty() {
            return bad("`scenes` names no folder, where the game's scenes are".to_owned());
        }
        for (index, scene) in self.scenes.iter().enumerate() {
            relative("scenes", scene)?;
            if !inside(scene, &self.assets) {
                let assets = &self.assets;
                return bad(format!(
                    "`scenes` holds `{scene}`, which isn't inside `{assets}`"
                ));
            }
            if self.scenes[..index].contains(scene) {
                return bad(format!("`scenes` holds `{scene}` twice"));
            }
        }
        relative("start", &self.start)?;
        if !self.start.ends_with(".ron") {
            let start = &self.start;
            return bad(format!(
                "`start` is `{start}`, which isn't a scene's `.ron` file"
            ));
        }
        if !(self.scenes.iter()).any(|scene| inside(&self.start, scene)) {
            let start = &self.start;
            return bad(format!(
                "`start` is `{start}`, which isn't in a scenes folder"
            ));
        }
        if let Some(theme) = &self.theme {
            relative("theme", theme)?;
            if !theme.ends_with(".theme") {
                return bad(format!("`theme` is `{theme}`, which isn't a `.theme` file"));
            }
        }
        for (index, font) in self.fallback_fonts.iter().enumerate() {
            relative("fallback_fonts", font)?;
            if ![".ttf", ".otf", ".font"]
                .iter()
                .any(|end| font.ends_with(end))
            {
                return bad(format!(
                    "`fallback_fonts` holds `{font}`, which isn't a `.ttf`, `.otf` or `.font` \
                     file"
                ));
            }
            if self.fallback_fonts[..index].contains(font) {
                return bad(format!("`fallback_fonts` holds `{font}` twice"));
            }
        }
        if self.fallback_fonts.len() > Self::MOST_FALLBACK_FONTS {
            return bad(format!(
                "`fallback_fonts` names {} fonts, more than the {} a game may have",
                self.fallback_fonts.len(),
                Self::MOST_FALLBACK_FONTS
            ));
        }
        if let Some(relay) = self.relay.as_deref().filter(|&relay| !is_relay(relay)) {
            return bad(format!(
                "`relay` is `{relay}`. Use `tls://host:port` or `host:port` with a port from 1 to \
                 65535. The host takes letters, digits, `.` and `-`, or an IPv6 address in brackets"
            ));
        }
        if let Some(icon) = &self.icon {
            relative("icon", icon)?;
            if !icon.ends_with(".png") {
                return bad(format!("`icon` is `{icon}`, which isn't a `.png` file"));
            }
        }
        for (index, texture) in self.textures.iter().enumerate() {
            relative("textures", texture)?;
            if self.textures[..index].contains(texture) {
                return bad(format!("`textures` holds `{texture}` twice"));
            }
        }
        Ok(())
    }

    /// The game's name as a player sees it: its package's name, capitalized, such as `Shards`.
    ///
    /// It names a shipped folder's executable, package and macOS bundle.
    pub fn name(&self) -> String {
        let mut chars = self.game.chars();
        let first = chars.next().map(|first| first.to_ascii_uppercase());
        first.into_iter().chain(chars).collect()
    }

    /// The manifest's canonical text.
    ///
    /// For a project [`check`](Self::check) passes, the text reads back unchanged. It has a part to
    /// a line, four spaces to a level, a comma after each part, and lines ending in `\n`. It has no
    /// line for an identifier, a theme, fallback fonts, a relay, an icon or textures the project
    /// doesn't have.
    pub fn text(&self) -> String {
        let (game, assets, start) = (&self.game, &self.assets, &self.start);
        let mut text = format!("(\n    game: \"{game}\",\n");
        if let Some(identifier) = &self.identifier {
            writeln!(text, "    identifier: Some(\"{identifier}\"),")
                .expect("a string takes any text");
        }
        writeln!(text, "    assets: \"{assets}\",\n    scenes: [")
            .expect("a string takes any text");
        for scene in &self.scenes {
            writeln!(text, "        \"{scene}\",").expect("a string takes any text");
        }
        writeln!(text, "    ],\n    start: \"{start}\",").expect("a string takes any text");
        if let Some(theme) = &self.theme {
            writeln!(text, "    theme: Some(\"{theme}\"),").expect("a string takes any text");
        }
        if !self.fallback_fonts.is_empty() {
            text.push_str("    fallback_fonts: [\n");
            for font in &self.fallback_fonts {
                writeln!(text, "        \"{font}\",").expect("a string takes any text");
            }
            text.push_str("    ],\n");
        }
        if let Some(relay) = &self.relay {
            writeln!(text, "    relay: Some(\"{relay}\"),").expect("a string takes any text");
        }
        if let Some(icon) = &self.icon {
            writeln!(text, "    icon: Some(\"{icon}\"),").expect("a string takes any text");
        }
        if !self.textures.is_empty() {
            text.push_str("    textures: [\n");
            for texture in &self.textures {
                writeln!(text, "        \"{texture}\",").expect("a string takes any text");
            }
            text.push_str("    ],\n");
        }
        text.push_str(")\n");
        text
    }

    /// The directory of the project `from` is in.
    ///
    /// It's `from` or its nearest ancestor holding a manifest and a `Cargo.toml`, the game crate's.
    /// Requiring the `Cargo.toml` keeps a stray manifest from being taken for a project. `None` if
    /// no such directory exists.
    pub fn find(from: &Path) -> Option<PathBuf> {
        let project = (from.ancestors())
            .find(|dir| dir.join(Self::FILE).is_file() && dir.join("Cargo.toml").is_file());
        project.map(Path::to_owned)
    }

    /// The asset root of the project whose manifest is in `dir`: `dir` itself for `.`.
    pub fn assets_dir(&self, dir: &Path) -> PathBuf {
        under(dir, &self.assets)
    }

    /// The start scene's path, for the manifest in `dir`.
    pub fn start_path(&self, dir: &Path) -> PathBuf {
        under(dir, &self.start)
    }

    /// The scenes folders' paths, for the manifest in `dir`.
    pub fn scene_dirs(&self, dir: &Path) -> Vec<PathBuf> {
        self.scenes.iter().map(|scene| under(dir, scene)).collect()
    }

    /// The icon's path, if any, for the manifest in `dir`.
    pub fn icon_path(&self, dir: &Path) -> Option<PathBuf> {
        self.icon.as_deref().map(|icon| under(dir, icon))
    }

    /// Whether `textures` holds `path`, a path from the asset root, or a folder it's inside.
    pub fn loads_texture(&self, path: &str) -> bool {
        (self.textures.iter()).any(|texture| path == texture || inside(path, texture))
    }
}

/// Checks that field `field`'s `path` [`is_relative`].
///
/// Fails with `project.bad`, naming the field.
fn relative(field: &str, path: &str) -> Result<(), Failure> {
    if is_relative(path) {
        return Ok(());
    }
    let message = format!(
        "`{field}` holds `{path}`, which isn't a path inside the project's directory: its parts \
         named, neither `.` nor `..`, with `/` between them"
    );
    Err(Failure::new(codes::PROJECT_BAD, message))
}

/// Whether `path` is inside a directory, relative to it.
///
/// - Its parts are named, neither `.` nor `..`, with `/` between them. Each part is one
///   [`Component::Normal`] as the OS reads it.
/// - It has no `\`, `:` or control character on any OS, because Windows reads `\` as a separator
///   and `:` as a drive's. So a path written on one OS, such as a fetch list on Linux, stays
///   inside on every other.
/// - No part ends in `.` or a space, or is a device's name (`CON`, `nul.txt`). On Windows such a
///   part names another file.
pub(crate) fn is_relative(path: &str) -> bool {
    let named = |part: &str| {
        let mut components = Path::new(part).components();
        matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(_)), None)
        ) && !part.ends_with(['.', ' '])
            && !is_windows_device(part)
    };
    let refused = |c: char| c.is_control() || c == '\\' || c == ':';
    !path.contains(refused) && path.split('/').all(named)
}

/// Whether Windows treats `part` as a reserved device name, in any case and with any extension.
///
/// Covers `CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, and `COM` or `LPT` followed by an
/// ASCII digit `0`–`9` or superscript `¹`, `²` or `³`. Checks the stem before the first `.` after
/// stripping trailing spaces, matching Windows NT path parsing (such as `con.game`, `nul .txt`,
/// `com0` and `lpt¹.ron`).
pub fn is_windows_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
        || stem.eq_ignore_ascii_case("CONIN$")
        || stem.eq_ignore_ascii_case("CONOUT$")
    {
        return true;
    }
    let Some((prefix, rest)) = stem.split_at_checked(3) else {
        return false;
    };
    if !(prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT")) {
        return false;
    }
    matches!(
        rest,
        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
    )
}

/// Whether `name` is a single safe directory or file name component across Unix and Windows.
///
/// Accepts 1 to 255 bytes that are neither `.` nor `..`, contain no path separators (`/` or `\`),
/// Windows-forbidden characters (`< > : " | ? *`) or control characters, do not end with `.` or a
/// space, and are not a Windows reserved device name ([`is_windows_device`]).
pub fn is_folder_name(name: &str) -> bool {
    let forbidden = |c: char| {
        c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
    };
    (1..=255).contains(&name.len())
        && !matches!(name, "." | "..")
        && !name.ends_with(['.', ' '])
        && !name.contains(forbidden)
        && !is_windows_device(name)
}

/// Whether `identifier` names a game apart from others, as [`Project::check`] says.
fn is_identifier(identifier: &str) -> bool {
    let named = |part: &str| {
        !part.is_empty() && (part.bytes()).all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    identifier.len() <= 255
        && identifier.contains('.')
        && identifier.split('.').all(named)
        // Windows takes `con.game` for the device too.
        && !is_windows_device(identifier)
}

/// Whether `address` is a relay's `tls://host:port` or `host:port`.
///
/// The host is letters, digits, `.` and `-`, a name or an IPv4 address, or an IPv6 address in
/// brackets. The port is 1 to 65535, in only digits.
fn is_relay(address: &str) -> bool {
    let address = address.strip_prefix("tls://").unwrap_or(address);
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    let port = !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port > 0);
    let host = match host.strip_prefix('[').and_then(|ip| ip.strip_suffix(']')) {
        Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && (host.chars()).all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        }
    };
    port && host
}

/// Whether `path` is inside directory `dir`, both relative paths. Every path is inside `.`.
fn inside(path: &str, dir: &str) -> bool {
    dir == "." || (path.strip_prefix(dir)).is_some_and(|rest| rest.starts_with('/'))
}

/// Relative `path` joined to `dir` a part at a time, so its separators are the OS's.
///
/// `dir` itself for `.`. A path [`is_relative`] passes joins only named parts, and no join of a
/// named part goes outside `dir`. A manifest's checks and a fetch list's checks keep their paths
/// that way.
pub(crate) fn under(dir: &Path, path: &str) -> PathBuf {
    let parts = path.split('/').filter(|&part| part != ".");
    parts.fold(dir.to_owned(), |under, part| under.join(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARDS: &str = "(\n    game: \"shards\",\n    assets: \".\",\n    scenes: [\n        \
                          \"scenes\",\n    ],\n    start: \"scenes/arena.ron\",\n)\n";

    fn shards() -> Project {
        Project {
            game: "shards".to_owned(),
            identifier: None,
            assets: ".".to_owned(),
            scenes: vec!["scenes".to_owned()],
            start: "scenes/arena.ron".to_owned(),
            theme: None,
            fallback_fonts: Vec::new(),
            relay: None,
            icon: None,
            textures: Vec::new(),
        }
    }

    #[test]
    fn a_project_reads_and_writes_back_to_its_bytes() {
        assert_eq!(shards().text(), SHARDS);
        assert_eq!(Project::parse(SHARDS), Ok(shards()));
        let nested = Project {
            game: "Big_Game-2".to_owned(),
            identifier: None,
            assets: "content".to_owned(),
            scenes: vec!["content/levels".to_owned(), "content/menus".to_owned()],
            start: "content/menus/title/main.ron".to_owned(),
            theme: None,
            fallback_fonts: Vec::new(),
            relay: None,
            icon: None,
            textures: Vec::new(),
        };
        assert_eq!(Project::parse(&nested.text()), Ok(nested));
        // An identifier, its line after the game's.
        let line = "    identifier: Some(\"com.night-owl.Shards2\"),\n    assets:";
        let identified = SHARDS.replace("    assets:", line);
        let project = Project {
            identifier: Some("com.night-owl.Shards2".to_owned()),
            ..shards()
        };
        assert_eq!(project.text(), identified);
        assert_eq!(Project::parse(&identified), Ok(project));
        // A theme, its line after the start scene's.
        let themed = SHARDS.replace(")\n", "    theme: Some(\"ui/night.theme\"),\n)\n");
        let project = Project {
            theme: Some("ui/night.theme".to_owned()),
            ..shards()
        };
        assert_eq!(project.text(), themed);
        assert_eq!(Project::parse(&themed), Ok(project));
        // Fallback fonts, their lines after the theme's.
        let fonts =
            "    fallback_fonts: [\n        \"fonts/jp.otf\",\n        \"fonts/kr.ttf\",\n    ],\n";
        let fallen = themed.replace(")\n", &format!("{fonts})\n"));
        let project = Project {
            theme: Some("ui/night.theme".to_owned()),
            fallback_fonts: vec!["fonts/jp.otf".to_owned(), "fonts/kr.ttf".to_owned()],
            ..shards()
        };
        assert_eq!(project.text(), fallen);
        assert_eq!(Project::parse(&fallen), Ok(project));
        // A relay, its line there without a theme.
        let relayed = SHARDS.replace(")\n", "    relay: Some(\"relay.example.com:7800\"),\n)\n");
        let project = Project {
            relay: Some("relay.example.com:7800".to_owned()),
            ..shards()
        };
        assert_eq!(project.text(), relayed);
        assert_eq!(Project::parse(&relayed), Ok(project));
        for relay in [
            "tls://relay.example.com:7800",
            "tls://203.0.113.7:7800",
            "tls://[2001:db8::7]:7800",
            "203.0.113.7:7800",
            "[2001:db8::7]:7800",
            "a-b.c:1",
            "x:65535",
        ] {
            let project = Project {
                relay: Some(relay.to_owned()),
                ..shards()
            };
            assert_eq!(Project::parse(&project.text()), Ok(project), "{relay}");
        }
        // An icon, its line after the relay's.
        let iconic = relayed.replace(")\n", "    icon: Some(\"art/icon.png\"),\n)\n");
        let project = Project {
            relay: Some("relay.example.com:7800".to_owned()),
            icon: Some("art/icon.png".to_owned()),
            ..shards()
        };
        assert_eq!(project.text(), iconic);
        assert_eq!(Project::parse(&iconic), Ok(project));
        // Textures code loads, their lines after the icon's.
        let loaded = iconic.replace(
            ")\n",
            "    textures: [\n        \"models/sponza\",\n        \"art/sky.png\",\n    ],\n)\n",
        );
        let project = Project {
            textures: vec!["models/sponza".to_owned(), "art/sky.png".to_owned()],
            relay: Some("relay.example.com:7800".to_owned()),
            icon: Some("art/icon.png".to_owned()),
            ..shards()
        };
        assert_eq!(project.text(), loaded);
        assert_eq!(Project::parse(&loaded), Ok(project.clone()));
        for (path, loads) in [
            ("models/sponza/a.png", true),
            ("models/sponza/textures/b.jpg", true),
            ("art/sky.png", true),
            ("models/sponza.png", false),
            ("models/sponzas/a.png", false),
            ("art/sky.png.meta", false),
        ] {
            assert_eq!(project.loads_texture(path), loads, "{path}");
        }
        let alone = SHARDS.replace(")\n", "    icon: Some(\"icon.png\"),\n)\n");
        assert_eq!(
            Project::parse(&alone).map(|project| project.icon),
            Ok(Some("icon.png".to_owned()))
        );
    }

    #[test]
    fn a_games_name_is_its_packages_capitalized() {
        assert_eq!(shards().name(), "Shards");
        let named = |game: &str| {
            Project {
                game: game.to_owned(),
                ..shards()
            }
            .name()
        };
        assert_eq!(named("foxball"), "Foxball");
        assert_eq!(named("my_game-2"), "My_game-2");
        assert_eq!(named("_hidden"), "_hidden");
    }

    #[test]
    fn a_project_refuses_what_its_fields_cant_be() {
        let refused = |text: &str| Project::parse(text).expect_err(text);
        let unknown = SHARDS.replace("    start:", "    name: \"Shards\",\n    start:");
        let missing = SHARDS.replace("    start: \"scenes/arena.ron\",\n", "");
        for (text, field) in [(unknown, "name"), (missing, "start")] {
            let failure = refused(&text);
            assert_eq!(failure.code, codes::PROJECT_BAD.as_str());
            assert!(failure.message.contains(field), "{failure:?}");
        }
        type Change = fn(&mut Project);
        let changed = |change: Change| {
            let mut project = shards();
            change(&mut project);
            project
        };
        let cases: [(Change, &str); _] = [
            (|p| p.identifier = Some(String::new()), "identifier"),
            (|p| p.identifier = Some("shards".to_owned()), "identifier"),
            (
                |p| p.identifier = Some("../shards".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("com..shards".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("com.shards.".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("com.my_shards".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("con.shards".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("com0.shards".to_owned()),
                "identifier",
            ),
            (
                |p| p.identifier = Some("lpt0.shards".to_owned()),
                "identifier",
            ),
            (|p| p.theme = Some("../night.theme".to_owned()), "theme"),
            (|p| p.theme = Some("/night.theme".to_owned()), "theme"),
            (|p| p.theme = Some("ui/night.ui".to_owned()), "theme"),
            (
                |p| p.fallback_fonts = vec!["../jp.otf".to_owned()],
                "fallback_fonts",
            ),
            (
                |p| p.fallback_fonts = vec!["fonts/jp.woff2".to_owned()],
                "fallback_fonts",
            ),
            (
                |p| p.fallback_fonts = vec!["a.ttf".to_owned(), "a.ttf".to_owned()],
                "fallback_fonts",
            ),
            (
                |p| p.fallback_fonts = (0..9).map(|n| format!("{n}.ttf")).collect(),
                "fallback_fonts",
            ),
            (|p| p.textures = vec!["../art".to_owned()], "textures"),
            (|p| p.textures = vec!["/art".to_owned()], "textures"),
            (
                |p| p.textures = vec!["art".to_owned(), "art".to_owned()],
                "textures",
            ),
            (|p| p.icon = Some("/icon.png".to_owned()), "icon"),
            (|p| p.icon = Some("../icon.png".to_owned()), "icon"),
            (|p| p.icon = Some("art/../icon.png".to_owned()), "icon"),
            (|p| p.icon = Some("icon.ico".to_owned()), "icon"),
            (|p| p.icon = Some("icon".to_owned()), "icon"),
            (|p| p.relay = Some("relay.example.com".to_owned()), "relay"),
            (
                |p| p.relay = Some("relay.example.com:0".to_owned()),
                "relay",
            ),
            (
                |p| p.relay = Some("relay.example.com:70000".to_owned()),
                "relay",
            ),
            (
                |p| p.relay = Some("relay.example.com:+80".to_owned()),
                "relay",
            ),
            (|p| p.relay = Some("relay.example.com:".to_owned()), "relay"),
            (|p| p.relay = Some(":7800".to_owned()), "relay"),
            (|p| p.relay = Some("a b:7800".to_owned()), "relay"),
            (|p| p.relay = Some("a/b:7800".to_owned()), "relay"),
            (|p| p.relay = Some("2001:db8::7:7800".to_owned()), "relay"),
            (|p| p.relay = Some("[not an ip]:7800".to_owned()), "relay"),
            (|p| p.relay = Some("https://r:7800".to_owned()), "relay"),
            (|p| p.relay = Some("TLS://r:7800".to_owned()), "relay"),
            (|p| p.relay = Some("tls://tls://r:7800".to_owned()), "relay"),
            (|p| p.relay = Some("tls://:7800".to_owned()), "relay"),
            (|p| p.relay = Some("tls://r:0".to_owned()), "relay"),
            (|p| p.relay = Some("tls://r:7800/path".to_owned()), "relay"),
            (|p| p.relay = Some("tls://::1:7800".to_owned()), "relay"),
            (|p| p.start = "/scenes/arena.ron".to_owned(), "start"),
            (|p| p.start = "C:/scenes/arena.ron".to_owned(), "start"),
            (|p| p.start = "scenes/../arena.ron".to_owned(), "start"),
            (|p| p.start = "scenes//arena.ron".to_owned(), "start"),
            (|p| p.start = "levels/arena.ron".to_owned(), "start"),
            (|p| p.start = "scenes/arena.txt".to_owned(), "start"),
            (|p| p.assets = "content".to_owned(), "scenes"),
            (|p| p.scenes.clear(), "scenes"),
            (|p| p.scenes.push("scenes".to_owned()), "scenes"),
            (|p| p.game = "2shards".to_owned(), "game"),
            (|p| p.game = "sh ards".to_owned(), "game"),
            // A name Cargo refuses, and every command in the workspace fails with it, because the
            // folder `gg new` makes of it is a member. Then names a folder can't have on Windows.
            (|p| p.game = "-shards".to_owned(), "game"),
            (|p| p.game = "nul".to_owned(), "game"),
            (|p| p.game = "Con".to_owned(), "game"),
            (|p| p.game = "COM0".to_owned(), "game"),
            (|p| p.game = "COM1".to_owned(), "game"),
            (|p| p.game = "lpt0".to_owned(), "game"),
        ];
        for (change, field) in cases {
            let project = changed(change);
            for failure in [project.check().expect_err(field), refused(&project.text())] {
                assert_eq!(failure.code, codes::PROJECT_BAD.as_str(), "{project:?}");
                assert!(failure.message.contains(field), "{project:?}: {failure:?}");
            }
        }
        // Names that start like a device's, or that start with `_`, are valid game names.
        for game in ["console", "com10", "lpt", "_nul"] {
            let project = Project {
                game: game.to_owned(),
                ..shards()
            };
            assert_eq!(project.check(), Ok(()), "{game}");
        }
        // Strings that would need escapes. They reach a project only through ron's escapes.
        for (from, to, field) in [
            ("\"shards\"", r#""sh\"ards""#, "game"),
            ("\"scenes\",", r#""scenes\\levels","#, "scenes"),
        ] {
            let failure = refused(&SHARDS.replace(from, to));
            assert_eq!(failure.code, codes::PROJECT_BAD.as_str());
            assert!(failure.message.contains(field), "{failure:?}");
        }
        let syntax = refused("(\n    game: shards,\n)\n");
        assert!(syntax.message.starts_with("2:"), "{syntax:?}");
    }

    /// Each part must be one named part on every OS, wherever its manifest or fetch list was
    /// written. So it has no `\`, drive, NUL or other control character, no trailing `.` or
    /// space, and no device's name, which Windows reads as another file. `under` keeps the path
    /// inside.
    #[test]
    fn a_relative_path_stays_inside_its_directory_on_every_os() {
        for path in [
            "models",
            "models/sponza/textures/a b.png",
            "games/x-y_z/scene.ron",
            ".gitignore",
            "console/cone.d/com10.png",
            "nulls.ron",
        ] {
            assert!(is_relative(path), "{path:?}");
            let dir = Path::new("project");
            assert!(under(dir, path).starts_with(dir), "{path:?}");
        }
        for path in [
            r"..\x",
            r"\x",
            r"a\..\..\b",
            r"models\x.gltf",
            "C:x",
            "C:/x",
            "/x",
            "a//b",
            "a/./b",
            "a/../b",
            "",
            "a\0b",
            "a\u{1b}b",
            "a/b\n",
            "x.",
            "models/x /a.png",
            "CON",
            "a/nul.txt",
            "Aux .png",
            "com0",
            "com1",
            "lpt0.txt",
            "LPT9.tar.gz",
            "COM\u{b9}",
            "lpt\u{b3}.png",
            "conin$",
            "CONOUT$.log",
        ] {
            assert!(!is_relative(path), "{path:?}");
        }
    }

    #[test]
    fn windows_device_and_folder_name_checks_cover_all_reserved_forms() {
        for device in [
            "CON",
            "con",
            "PRN",
            "prn.txt",
            "AUX",
            "aux .png",
            "NUL",
            "nul .txt",
            "CONIN$",
            "conin$.log",
            "CONOUT$",
            "ConOut$ .txt",
            "con.game",
            "COM0",
            "com0.ron",
            "COM1",
            "COM9",
            "LPT0",
            "lpt0.txt",
            "LPT1",
            "LPT9",
            "COM¹",
            "com²",
            "COM³.png",
            "LPT¹",
            "lpt¹.ron",
            "LPT²",
            "lpt³ .txt",
            "CON   ",
        ] {
            assert!(is_windows_device(device), "{device:?}");
            assert!(!is_folder_name(device), "{device:?}");
        }
        for safe in [
            "console",
            "com10",
            "lpt10",
            "com",
            "lpt",
            "_nul",
            "nulls.ron",
            "conin",
            "conout",
            "com.studio.game",
            "Shards",
            "my-game_2",
            "My layout_2-b",
            "Ünïcödé 名前",
            ".gitignore",
            &"x".repeat(255),
        ] {
            assert!(!is_windows_device(safe), "{safe:?}");
            assert!(is_folder_name(safe), "{safe:?}");
        }
        assert!(!is_windows_device(""));
        assert!(!is_windows_device("."));
        assert!(!is_windows_device(".."));
        assert!(!is_windows_device(" CON"));
        for bad in [
            "",
            ".",
            "..",
            "...",
            "foo.",
            "foo ",
            " ",
            "a/b",
            r"a\b",
            "/a",
            r"\a",
            "a<b",
            "a>b",
            "a:b",
            "C:",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\0b",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\u{1b}b",
            "a\u{7f}b",
            &"x".repeat(256),
        ] {
            assert!(!is_folder_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_project_is_found_beside_a_cargo_manifest_above_where_tools_run() {
        let root = std::env::temp_dir().join(format!("gg-api-project-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (game, stray) = (root.join("games/game"), root.join("stray"));
        fs::create_dir_all(game.join("src")).unwrap();
        fs::create_dir_all(&stray).unwrap();
        fs::write(game.join(Project::FILE), SHARDS).unwrap();
        fs::write(game.join("Cargo.toml"), "").unwrap();
        fs::write(stray.join(Project::FILE), SHARDS).unwrap();
        assert_eq!(Project::find(&game.join("src")), Some(game.clone()));
        assert_eq!(Project::find(&stray), None);
        let project = Project::read(&game).expect("the project");
        assert_eq!(project.assets_dir(&game), game);
        assert_eq!(
            project.start_path(&game),
            game.join("scenes").join("arena.ron")
        );
        assert_eq!(project.scene_dirs(&game), [game.join("scenes")]);
        let missing = Project::read(&stray.join("none"))
            .err()
            .map(|failure| failure.code);
        assert_eq!(missing.as_deref(), Some(codes::PROJECT_READ.as_str()));
        fs::remove_dir_all(&root).unwrap();
    }
}
