//! What a traced reference is kept by: a digest of everything the light in it depends on.
//!
//! - The tracer, by the digest the game gives (`ViewportState::tracer`), and with it how many
//!   times paths bounce when all of a view's light is asked for.
//! - The scene's text, without its environments' settings that only the raster reads
//!   ([`RASTER_ONLY`]) or that are unset, and without its other views. So tuning those, a setting that
//!   the engine adds, or another view keeps the references.
//! - Every file the scene leads to, by asset ID or by path: prefabs, models, their buffers and
//!   textures, scripts, and each one's ID file.
//! - The view, by its name and by the viewpoint the game drew from.
//! - The size, the paths, the tick and the part of the light, whose paths bounce 0 times.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use gg_sha256::{Hasher, hex};

/// The fields of an `Environment` that no path reads: what follows the light, and what the raster
/// approximates it by.
const RASTER_ONLY: [&str; 12] = [
    "ambient_occlusion",
    "antialiasing",
    "auto_exposure",
    "bloom",
    "bounce_light",
    "color_grading",
    "depth_of_field",
    "fog",
    "lens",
    "motion_blur",
    "reflections",
    "tonemapper",
];

/// Extensions of files that name others.
const NAMING: [&str; 7] = ["ron", "prefab", "gltf", "glb", "luau", "model", "material"];

/// The key of `parts`, each a name and its value: 32 hex digits.
pub(super) fn key(parts: &[(&str, &str)]) -> String {
    let mut hash = Hasher::new();
    for (name, value) in parts {
        // Each length keeps one part's end apart from the next one's start.
        for text in [name, value] {
            hash.update(&(text.len() as u64).to_le_bytes());
            hash.update(text.as_bytes());
        }
    }
    hex(&hash.finalize())[..32].to_owned()
}

/// `text`, a scene's or a prefab's, without what [`RASTER_ONLY`] names in its environments, and
/// what's `None` there.
fn traced_text(text: &str) -> String {
    const START: &str = "Environment: (";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(START) {
        let (before, after) = rest.split_at(at + START.len());
        out.push_str(before);
        let end = value_end(after, ')');
        let (mut fields, after) = after.split_at(end);
        while !fields.is_empty() {
            let end = value_end(fields, ',');
            // With its comma.
            let (field, more) = fields.split_at((end + 1).min(fields.len()));
            let (name, value) = field.split_once(':').unwrap_or((field, ""));
            let unset = value.trim().trim_end_matches(',') == "None";
            if !unset && !RASTER_ONLY.contains(&name.trim()) {
                out.push_str(field);
            }
            fields = more;
        }
        rest = after;
    }
    out + rest
}

/// `text`, a scene's, without the entities of its views but `view`'s: what they hold, their cameras
/// and what they put in the world, isn't there while another shows.
fn of_view(text: &str, view: &str) -> String {
    const START: &str = "entities: {";
    let Some(at) = text.find(START) else {
        return text.to_owned();
    };
    let (before, after) = text.split_at(at + START.len());
    let (mut entities, after) = after.split_at(value_end(after, '}'));
    let named = format!("Name: (\"{view}\")");
    let mut out = before.to_owned();
    while !entities.is_empty() {
        let end = value_end(entities, ',');
        // With its comma.
        let (entity, more) = entities.split_at((end + 1).min(entities.len()));
        let is_view = entity.split_whitespace().any(|word| word == "View:");
        if !is_view || entity.contains(&named) {
            out.push_str(entity);
        }
        entities = more;
    }
    out + after
}

/// Where `ends` comes in `text` outside every bracket opened and every string begun there, or a
/// bracket closes that wasn't opened there; else `text`'s length.
fn value_end(text: &str, ends: char) -> usize {
    let (mut depth, mut quoted, mut escaped) = (0_u32, false, false);
    for (at, of) in text.char_indices() {
        match of {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            _ if quoted => {}
            _ if of == ends && depth == 0 => return at,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return at,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

/// The project's files by asset ID, as its ID files give them.
pub(super) struct Assets {
    root: PathBuf,
    by_id: HashMap<String, PathBuf>,
}

impl Assets {
    /// Reads the ID files under `root`, the project's directory.
    pub(super) fn read(root: &Path) -> Self {
        let mut by_id = HashMap::new();
        let mut folders = vec![root.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else if path
                    .extension()
                    .is_some_and(|extension| extension == "meta")
                    && let Ok(text) = fs::read_to_string(&path)
                    && let Some(id) = strings(&text).find(|text| is_id(text))
                {
                    by_id.insert(id.to_owned(), path.with_extension(""));
                }
            }
        }
        Self {
            root: root.to_owned(),
            by_id,
        }
    }

    /// Every file `scene` leads to by its `text`, itself and ID files among them.
    fn reached(&self, scene: &Path, text: &str) -> BTreeSet<PathBuf> {
        let mut reached = BTreeSet::new();
        let mut waiting = vec![scene.to_owned()];
        while let Some(path) = waiting.pop() {
            if !path.is_file() || !reached.insert(path.clone()) {
                continue;
            }
            let mut meta = path.clone().into_os_string();
            meta.push(".meta");
            waiting.push(meta.into());
            let extension = path.extension().and_then(|extension| extension.to_str());
            if !extension.is_some_and(|extension| NAMING.contains(&extension)) {
                continue;
            }
            let text = match path == scene {
                true => Some(text.to_owned()),
                false => naming_text(&path),
            };
            let Some(text) = text else {
                continue;
            };
            let beside = path.parent().unwrap_or(&self.root);
            for named in strings(&text) {
                if let Some(asset) = self.by_id.get(named) {
                    waiting.push(asset.clone());
                } else if named.contains('.') && !named.starts_with("data:") {
                    let named = named.replace("%20", " ");
                    waiting.extend([beside, &self.root].map(|folder| folder.join(&named)));
                }
            }
        }
        reached
    }
}

/// What of the file at `path` names other files: its text, or a `.glb`'s JSON.
fn naming_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if !bytes.starts_with(b"glTF") {
        return String::from_utf8(bytes).ok();
    }
    // A header of 12 bytes, then the JSON's length, its kind and itself.
    let length = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
    let json = bytes.get(20..20_usize.checked_add(length)?)?;
    Some(String::from_utf8_lossy(json).into_owned())
}

/// The quoted strings in `text`, those with escapes cut at them.
fn strings(text: &str) -> impl Iterator<Item = &str> {
    text.split('"').skip(1).step_by(2)
}

fn is_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Files' digests, kept in a file by their sizes and times, because a scene's models hold
/// gigabytes that seldom change.
pub(super) struct Digests {
    file: PathBuf,
    kept: BTreeMap<PathBuf, (String, String)>,
}

impl Digests {
    /// Those kept in `file`, a line each: a digest, a stamp, and the path.
    pub(super) fn read(file: PathBuf) -> Self {
        let text = fs::read_to_string(&file).unwrap_or_default();
        let kept = text.lines().filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let (digest, stamp, path) = (parts.next()?, parts.next()?, parts.next()?);
            Some((path.into(), (digest.to_owned(), stamp.to_owned())))
        });
        Self {
            kept: kept.collect(),
            file,
        }
    }

    /// A digest of `scene`'s text as paths read it while its `view` shows, or its one view, and of
    /// every other file that leads to, by their paths from `assets`' root.
    pub(super) fn scene(
        &mut self,
        assets: &Assets,
        scene: &Path,
        view: Option<&str>,
    ) -> std::io::Result<String> {
        let shown = fs::read_to_string(scene)?;
        let shown = view.map_or_else(|| shown.clone(), |view| of_view(&shown, view));
        let mut text = String::new();
        for path in assets.reached(scene, &shown) {
            let named = path.strip_prefix(&assets.root).unwrap_or(&path);
            let holds_environments = (path.extension())
                .is_some_and(|extension| extension == "ron" || extension == "prefab");
            let digest = if path == scene {
                gg_sha256::sha256(traced_text(&shown).as_bytes())
            } else if holds_environments {
                gg_sha256::sha256(traced_text(&fs::read_to_string(&path)?).as_bytes())
            } else {
                self.of(&path)?
            };
            writeln!(text, "{digest} {}", named.display()).expect("a String takes it");
        }
        Ok(gg_sha256::sha256(text.as_bytes()))
    }

    /// The digest of the file at `path`: the one kept while its size and time are the same.
    fn of(&mut self, path: &Path) -> std::io::Result<String> {
        let metadata = fs::metadata(path)?;
        let modified = metadata.modified()?.duration_since(UNIX_EPOCH);
        let modified = modified.map_or(0, |since| since.as_nanos());
        let stamp = format!("{}-{modified}", metadata.len());
        if let Some((digest, kept)) = self.kept.get(path)
            && *kept == stamp
        {
            return Ok(digest.clone());
        }
        let digest = gg_sha256::sha256(&fs::read(path)?);
        self.kept.insert(path.to_owned(), (digest.clone(), stamp));
        Ok(digest)
    }

    /// Keeps them for the next run.
    pub(super) fn write(&self) -> std::io::Result<()> {
        let lines: Vec<String> = (self.kept.iter())
            .map(|(path, (digest, stamp))| format!("{digest} {stamp} {}\n", path.display()))
            .collect();
        fs::write(&self.file, lines.concat())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_changes_with_any_part() {
        let parts = [("scene", "a"), ("view", "b"), ("paths", "4096")];
        let kept = key(&parts);
        assert_eq!(kept.len(), 32);
        assert_eq!(key(&parts), kept);
        for at in 0..parts.len() {
            let mut other = parts;
            other[at].1 = "c";
            assert_ne!(key(&other), kept);
        }
        // Parts don't run into each other.
        assert_ne!(key(&[("a", "bc")]), key(&[("ab", "c")]));
    }

    #[test]
    fn what_only_the_raster_reads_keeps_a_scenes_references() {
        let scene = |exposure: &str, bounce: &str, fog: &str| {
            format!(
                "(entities: {{\"1\": (Environment: (exposure: {exposure}, sky: Image(\"ab\"), \
                 bounce_light: {bounce}, bloom: 0.04, fog: {fog},\n), Name: (\"a), fog: 2\"), \
                 fog: 3)}})"
            )
        };
        let kept = traced_text(&scene("11.8", "Some((spacing: 1.0,))", "None"));
        let tuned = scene("11.8", "None", "Some((color: (1.0, 0.5, 0.2)))");
        assert_eq!(traced_text(&tuned), kept);
        assert_ne!(traced_text(&scene("12.0", "None", "None")), kept);
        // A setting left unset is as if the scene didn't have it.
        let added = tuned.replace("11.8,", "11.8, emission_luminance: None,");
        assert_eq!(traced_text(&added), kept);
        let set = tuned.replace("11.8,", "11.8, emission_luminance: Some(1.0),");
        assert_ne!(traced_text(&set), kept);
        // Only the environment's own fields go.
        for part in [
            "exposure: 11.8",
            "Image(\"ab\")",
            "(\"a), fog: 2\")",
            "fog: 3)})",
        ] {
            assert!(kept.contains(part), "no {part} in {kept}");
        }
        assert!(!kept.contains("bounce_light") && !kept.contains("0.04"));
        assert_eq!(traced_text("no environments"), "no environments");
    }

    /// A view's digest is of its own entity and of what no view holds. So another view's changes,
    /// one added and the files that only they lead to keep its reference.
    #[test]
    fn other_views_keep_a_views_references() {
        let view = |name: &str, holds: &str| {
            format!(
                "\"{name}1\": (\n    Name: (\"{name}\"),\n    Scenery: (\"{holds}\"),\n    View: \
                 (\n        order: 1,\n    ),\n),"
            )
        };
        let scene = |views: &str| {
            format!("(entities: {{\n\"0\": (Name: (\"View: {{\"), Light: (1)),\n{views}\n}})")
        };
        let [a, b] = [view("a", "a.prefab"), view("b", "b.prefab")];
        let kept = of_view(&scene(&(a.clone() + &b)), "a");
        assert!(kept.contains("a.prefab") && kept.contains("Light: (1)") && kept.ends_with("})"));
        assert!(!kept.contains("b.prefab"));
        let more = scene(&(a.clone() + &view("b", "other.prefab") + &view("c", "c.prefab")));
        assert_eq!(of_view(&more, "a"), kept);
        assert_ne!(
            of_view(&scene(&(view("a", "other.prefab") + &b)), "a"),
            kept
        );
        assert_eq!(of_view("(resources: {})", "a"), "(resources: {})");
    }

    /// A scene's digest follows its files by ID and by path, a model's texture among them, and
    /// changes with each, but not with a file nothing names.
    #[test]
    fn a_scenes_digest_covers_the_files_it_leads_to() {
        let root = std::env::temp_dir().join(format!("gg-lab-key-{}", std::process::id()));
        let write = |path: &str, bytes: &[u8]| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
            fs::write(path, bytes).expect("a file");
        };
        write("scenes/a.ron", b"(ModelRoot: (\"00112233445566aa\"))");
        write("models/a.gltf.meta", b"(\n    id: \"00112233445566aa\",\n)");
        write("models/a.gltf", br#"{"images":[{"uri":"tex/a%20b.png"}]}"#);
        write("models/tex/a b.png", b"red");
        write("models/other.png", b"blue");
        let digest = |kept: &str| {
            let assets = Assets::read(&root);
            let mut digests = Digests::read(root.join(kept));
            let scene = root.join("scenes/a.ron");
            let digest = digests.scene(&assets, &scene, None).expect("a digest");
            digests.write().expect("kept");
            let text = fs::read_to_string(&scene).expect("the scene");
            (digest, assets.reached(&scene, &text).len())
        };
        let (first, reached) = digest("digests");
        assert_eq!(reached, 4);
        assert_eq!(digest("digests").0, first);
        write("models/other.png", b"other");
        assert_eq!(digest("digests").0, first);
        for (path, bytes) in [
            ("models/tex/a b.png", &b"green"[..]),
            (
                "models/a.gltf.meta",
                b"(id: \"00112233445566aa\", smooth: true)",
            ),
            (
                "scenes/a.ron",
                b"(ModelRoot: (\"00112233445566aa\"), Name: (\"b\"))",
            ),
        ] {
            write(path, bytes);
            assert_ne!(digest("digests").0, first, "{path}");
        }
        fs::remove_dir_all(&root).expect("removed");
    }
}
