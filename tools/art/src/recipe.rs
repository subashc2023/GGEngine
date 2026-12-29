//! Recipes: a game's art as source, and stamps of what each was last built from
//! (ARCHITECTURE.md's Art).
//!
//! A recipe is `art/<name>.art` beside the project's `project.ron`, as RON. Its stages run in
//! order:
//!
//! 1. `bake`: models drawn into sprite sheets in a look.
//! 2. `draw`: pixel art drawn from text into sheets, over the bake's poses if it takes any.
//! 3. `craft`: steps in a Craft app, headless, that write pictures: flat art, or paint over the
//!    sheets.
//! 4. `pixel`: pixel-art passes over the bake's sheets and the pictures stages wrote.
//!
//! Its stamp, `art/<name>.stamp`, holds the SHA-256 of each file it read and wrote, so [`status`]
//! tells what's stale without the cooker or the Craft apps, and what its build found wrong.
//!
//! Paths of drawings and steps are from the recipe's folder. Paths of models, sheets and pictures
//! are from the asset root, with `/` between folders.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read as _, Write as _},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use gg_api::asset::{AssetKind, Meta};
use gg_api::{Failure, Look, Project, Sheet};

use crate::cells::Moved;
use crate::codes;
use crate::craft::App;
use crate::draw::Drawing;
use crate::pixel::Passes;

/// The folder of a project's recipes, beside its manifest.
pub const FOLDER: &str = "art";

/// A recipe's extension.
pub const EXTENSION: &str = "art";

/// A stamp's extension.
pub const STAMP: &str = "stamp";

/// The extension of the engine's own model files, Luau that makes shapes.
pub const MODEL: &str = "model";

/// What names a file of the engine's own in a stamp, before its name.
///
/// They are Luau that a model ran, as `gg:biped`, a look, as `gg:side.ron`, a drawing's kit, as
/// `gg:tiny.px`, and `gg:baker` for all that bakes. A model's errors name modules so too.
pub const OWN: &str = "gg:";

/// Where the engine's own Luau is in its checkout, its bodies in a folder of their own.
const MODULES: &str = "crates/gg-engine/src/luau";
const BODIES: &str = "bodies";

/// Where the built-in looks are in the engine's checkout.
const LOOKS: &str = "crates/gg-api/src/looks";

/// What stands for the modeler, the mesher and the baker, which draw a bake's sheets: a picture of
/// theirs in the engine's checkout. A test rewrites it as what they draw changes.
const BAKER: &str = "baker";
const BAKED: &str = "tools/cook/tests/references/baker.png";

/// Findings that art is never left with, so [`status`]'s caller refuses them in a check: an outline
/// that's cut off, one whose corners differ, and a scene that shows other art than it did.
pub const FAULTS: [&str; 3] = ["px.unlined", "px.corners", "sheet.moved"];

/// The most findings a stamp holds in full.
const FEW: usize = 4;

/// A recipe, as its file holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    #[serde(default)]
    pub bake: Option<Bake>,
    #[serde(default)]
    pub draw: Vec<Draw>,
    #[serde(default)]
    pub craft: Option<Craft>,
    #[serde(default)]
    pub pixel: Option<Pixel>,
}

/// A recipe's bake stage: models drawn into sheets in a look.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bake {
    /// The models, from the asset root, a column of the sheets each.
    pub models: Vec<String>,
    /// The sheets, from the asset root, without an extension: `<sheet>.png` and the rest.
    pub sheet: String,
    /// The look, by name: the asset root's `looks/<look>.ron`, else a built-in one.
    pub look: String,
    #[serde(default)]
    pub frame: Frame,
    /// Rows each model faces, if not the look's.
    #[serde(default)]
    pub directions: Option<u32>,
    /// Degrees counterclockwise from +X that row 0 faces, if not the look's: 0 right, -90 toward
    /// the viewer.
    #[serde(default)]
    pub front: Option<f32>,
    /// Frames a second drawn of the models' clips; 12 if none is given.
    #[serde(default)]
    pub rate: Option<f32>,
    /// The clips drawn, by name and in this order, of each model that has them. All if none is
    /// named. `idle@6` is drawn at 6 frames a second, whatever `rate` is, and `walk:4` as 4 frames in
    /// all.
    #[serde(default)]
    pub clips: Vec<String>,
    /// Whether models stand, a cell each, their clips left out: a character on a sheet of props.
    #[serde(default)]
    pub still: bool,
    /// Pixels round each cell that repeat its edge.
    #[serde(default)]
    pub gutter: u32,
    /// Models across the sheets before the next row of them; 0 for all.
    #[serde(default)]
    pub columns: u32,
    /// Whether a shadow sheet is drawn, from the look's light.
    #[serde(default = "yes")]
    pub shadow: bool,
    /// How many times the look's pixels a metre it's drawn at, without ink: more than 1 to pose a
    /// drawing.
    #[serde(default = "one")]
    pub fine: u32,
}

fn one() -> u32 {
    1
}

/// One of a recipe's drawings: pixel art as text ([`crate::draw`]) and the sheet drawn from it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draw {
    /// The `.px` file, from the recipe's folder.
    pub file: String,
    /// The sheet, from the asset root, without an extension.
    pub sheet: String,
}

fn sheet_files(sheet: &str) -> [PathBuf; 2] {
    let base = Path::new(sheet);
    [
        base.with_added_extension(Sheet::EXTENSION),
        Sheet::picture(base, "color"),
    ]
}

impl Bake {
    fn required_outputs(&self) -> Vec<PathBuf> {
        let mut files = Vec::from(sheet_files(&self.sheet));
        if self.fine > 1 {
            files.push(Path::new(&self.sheet).with_added_extension(crate::draw::FLAT));
        }
        files
    }
}

fn yes() -> bool {
    true
}

/// A recipe's Craft stage: steps run in one headless session of a Craft app.
///
/// The session reads the recipe's folder and the asset root. It writes only in the build's
/// private folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Craft {
    /// `photocraft`, `vectorcraft` or `anicraft`.
    pub app: String,
    /// The steps, from the recipe's folder: a JSON array of `{"tool": NAME, "args": {...}}`. In
    /// their strings, `{assets}` names the build's private output root, `{source_assets}` the
    /// original asset root for reads, and `{art}` the recipe's folder. All are absolute paths.
    pub steps: String,
    /// The files they write, from the asset root. Each must exist after they run.
    pub writes: Vec<String>,
    /// Other files they read, such as pictures to import, from the recipe's folder.
    #[serde(default)]
    pub uses: Vec<String>,
}

/// A recipe's pixel stage: passes over the bake's sheets and pictures other stages wrote
/// ([`crate::pixel::apply`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pixel {
    /// Pictures, from the asset root, taken as colors. Each is one the Craft stage writes,
    /// because the passes change it in place.
    #[serde(default)]
    pub pictures: Vec<String>,
    /// As [`Passes::alpha`].
    #[serde(default = "half")]
    pub alpha: Option<u8>,
    /// As [`Passes::colors`].
    #[serde(default)]
    pub colors: Option<u32>,
    /// As [`Passes::outline`].
    #[serde(default)]
    pub outline: Option<String>,
    /// As [`Passes::normals`].
    #[serde(default)]
    pub normals: Option<u32>,
    /// As [`Passes::exact`].
    #[serde(default = "yes")]
    pub exact: bool,
}

fn half() -> Option<u8> {
    Some(128)
}

impl Pixel {
    /// Its passes.
    pub fn passes(&self) -> Passes {
        Passes {
            alpha: self.alpha,
            colors: self.colors,
            outline: self.outline.clone(),
            normals: self.normals,
            exact: self.exact,
        }
    }
}

/// What a bake's cells are framed round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Frame {
    /// The models' origin, at the same pixel of every cell.
    #[default]
    Pivot,
    /// A square of ground this many metres a side, which tiles; in a level look, a wall's.
    Tile(f32),
    /// A backdrop's layer this many metres wide, which repeats across.
    Strip(f32),
}

impl Recipe {
    /// Reads and checks the recipe at `path`.
    ///
    /// # Errors
    ///
    /// - `recipe.read`: the file can't be read.
    /// - `recipe.bad`: its text isn't a recipe's, or [`check`](Self::check) fails. The message
    ///   starts with the path.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        Self::read_source(path).map(|(recipe, _)| recipe)
    }

    fn read_source(path: &Path) -> Result<(Self, String), Failure> {
        let text = fs::read_to_string(path).map_err(|error| {
            let message = format!("can't read the recipe {}: {error}", path.display());
            Failure::new(codes::RECIPE_READ, message)
        })?;
        let bad = |message: String| {
            Failure::new(codes::RECIPE_BAD, format!("{}: {message}", path.display()))
        };
        let recipe: Self = ron::from_str(&text).map_err(|error| {
            let at = error.span.end;
            bad(format!("{}:{}: {}", at.line, at.col, error.code))
        })?;
        recipe.check().map_err(|failure| bad(failure.message))?;
        Ok((recipe, text))
    }

    /// Checks its stages.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: no stage; a Craft stage that writes nothing; a bake of no models, zero directions, or an invalid look name; a Craft app that
    ///   isn't one; a pixel stage with nothing to pass over, a picture no stage writes, or passes
    ///   that don't check; a path that isn't a safe cross-OS relative path inside its folder.
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::RECIPE_BAD, message));
        if self.bake.is_none()
            && self.draw.is_empty()
            && self.craft.is_none()
            && self.pixel.is_none()
        {
            return bad("it has no stage: give it `bake`, `draw`, `craft` or `pixel`".to_owned());
        }
        let mut paths = Vec::new();
        if let Some(bake) = &self.bake {
            if bake.models.is_empty() {
                return bad("its bake has no models".to_owned());
            }
            if bake.directions == Some(0) {
                return bad("its bake's directions is 0, not at least 1".to_owned());
            }
            if !gg_api::is_folder_name(&bake.look) || bake.look.contains("..") {
                return bad(format!(
                    "its bake's look {:?} isn't a plain look name",
                    bake.look
                ));
            }
            if let Frame::Tile(side) | Frame::Strip(side) = bake.frame
                && !(side.is_finite() && side > 0.0)
            {
                return bad(format!("its tile or strip is {side} m, not above 0"));
            }
            if let Some(rate) = bake.rate
                && !(rate.is_finite() && rate > 0.0)
            {
                return bad(format!("its rate is {rate} frames a second, not above 0"));
            }
            if let Some(front) = bake.front
                && !front.is_finite()
            {
                return bad(format!("its front is {front}°, not a number"));
            }
            if !(1..=32).contains(&bake.fine) {
                return bad(format!("its bake's fine is {}, not 1 to 32", bake.fine));
            }
            paths.extend(&bake.models);
            paths.push(&bake.sheet);
        }
        for (at, draw) in self.draw.iter().enumerate() {
            let baked = self.bake.iter().map(|bake| &bake.sheet);
            let before = self.draw[..at].iter().map(|draw| &draw.sheet);
            if baked.chain(before).any(|sheet| *sheet == draw.sheet) {
                return bad(format!("two of its stages write the sheet {}", draw.sheet));
            }
            paths.extend([&draw.file, &draw.sheet]);
        }
        if let Some(craft) = &self.craft {
            App::named(&craft.app)
                .map_err(|failure| Failure::new(codes::RECIPE_BAD, failure.message))?;
            if craft.writes.is_empty() {
                return bad("its Craft stage writes nothing: list what it writes".to_owned());
            }
            paths.push(&craft.steps);
            paths.extend(&craft.uses);
            paths.extend(&craft.writes);
        }
        if let Some(pixel) = &self.pixel {
            if self.bake.is_none() && pixel.pictures.is_empty() {
                return bad("its pixel stage has no bake and no pictures to pass over".to_owned());
            }
            let written = self.writes();
            if let Some(picture) =
                (pixel.pictures.iter()).find(|picture| !written.contains(picture))
            {
                return bad(format!(
                    "its pixel stage's {picture} isn't a file its Craft stage writes: \
                     the passes change it in place"
                ));
            }
            (pixel.passes().check())
                .map_err(|failure| Failure::new(codes::RECIPE_BAD, failure.message))?;
            paths.extend(&pixel.pictures);
        }
        for path in paths {
            if !is_recipe_path(path) {
                return bad(format!(
                    "{path:?} isn't a safe relative path inside its folder: use `/` between \
                     portable path names with no `..`, drive, control or Windows-forbidden \
                     characters, trailing `.` or space, or reserved device names"
                ));
            }
        }
        Ok(())
    }

    /// Every file its stages may write, from the asset root, without their ID files. A bake writes
    /// the maps that its look and its models call for.
    pub fn outputs(&self) -> Vec<PathBuf> {
        let mut outputs = self.required_outputs();
        if let Some(bake) = &self.bake {
            let maps = Sheet::MAPS.into_iter().filter(|map| *map != "color");
            outputs.extend(maps.map(|map| Sheet::picture(Path::new(&bake.sheet), map)));
        }
        outputs
    }

    /// The files every build must put in the stamp, excluding optional maps.
    pub fn required_outputs(&self) -> Vec<PathBuf> {
        let mut outputs: Vec<PathBuf> = self.writes().into_iter().map(PathBuf::from).collect();
        outputs.extend(self.bake.iter().flat_map(Bake::required_outputs));
        outputs.extend(self.draw.iter().flat_map(|draw| sheet_files(&draw.sheet)));
        outputs
    }

    /// The files its Craft stage writes, from the asset root.
    pub fn writes(&self) -> Vec<&String> {
        (self.craft.iter())
            .flat_map(|craft| &craft.writes)
            .collect()
    }
}

/// The modules that the `.model` file at `path` requires by a string, and those they do, each once.
///
/// It finds them for a watcher before a build succeeds, after which the stamp holds what ran. A path
/// made as the file runs isn't found.
fn required(path: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut left = vec![path.to_path_buf()];
    while let Some(file) = left.pop() {
        // One that can't be read fails its build.
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for (at, word) in text.match_indices("require") {
            let rest = text[at + word.len()..].trim_start_matches(['(', ' ']);
            let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                continue;
            };
            let Some(spec) = rest[1..]
                .split(quote)
                .next()
                .filter(|spec| spec.starts_with('.'))
            else {
                continue;
            };
            // As the engine finds it: `./kit.v2` is `kit.v2.luau`.
            let name = format!("{}.luau", spec.trim_end_matches(".luau"));
            let module = plain(&file.parent().unwrap_or(Path::new("")).join(name));
            if module.is_file() && !found.contains(&module) {
                found.push(module.clone());
                left.push(module);
            }
        }
    }
    found.sort();
    found
}

/// `path` without its `.` and `..` that say where they lead.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for part in path.components() {
        let last = plain.components().next_back();
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(last, Some(Component::Normal(_))) => _ = plain.pop(),
            part => plain.push(part),
        }
    }
    plain
}

/// The files that `text`, Craft steps', names after `placeholder`, in `folder`.
fn named_in(text: &str, placeholder: &str, folder: &Path) -> Vec<PathBuf> {
    let after = text.split(placeholder).skip(1);
    let paths = after.filter_map(|rest| {
        let rest = rest.strip_prefix('/')?;
        // A string's end, then whatever else can end a path inside one.
        let whole = rest.split(['"', '\\', '\n']).next()?;
        let short = whole.split(['\'', '`', ',', ';', ')', ' ']).next()?;
        let files = [whole, short].map(|path| folder.join(path));
        files.into_iter().find(|file| file.is_file())
    });
    paths.collect()
}

/// Whether `path` is an input as [`Place::shown`] gives it: a file in the project, one of the engine's
/// own, or one outside the project, by the folders up to it.
///
/// Its name is what a model gives it, even one that Windows forbids, as an input is only read.
fn is_input(path: &str) -> bool {
    let mut path = path.strip_prefix(OWN).unwrap_or(path);
    while let Some(rest) = path.strip_prefix("../") {
        path = rest;
    }
    path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Whether `path` is a safe cross-OS relative path inside its folder, with `/` between parts.
fn is_recipe_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            let mut components = Path::new(part).components();
            matches!(
                (components.next(), components.next()),
                (Some(Component::Normal(_)), None)
            ) && gg_api::is_folder_name(part)
        })
}

/// Checks that `name` is a single recipe name inside its folder.
///
/// # Errors
///
/// - `recipe.bad`: `name` is empty, isn't a safe single path component across Unix and Windows, or
///   contains `..`.
pub fn check_name(name: &str) -> Result<(), Failure> {
    let bad = || {
        let message = format!(
            "{name:?} isn't a recipe name: use a plain name without `/`, `\\`, `:`, `..`, \
             control or Windows-forbidden characters, trailing `.` or space, or reserved device \
             names"
        );
        Failure::new(codes::RECIPE_BAD, message)
    };
    if !gg_api::is_folder_name(name) || name.contains("..") {
        return Err(bad());
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(bad()),
    }
}

/// Where a project's recipes, assets and stamps are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The project's folder, holding `project.ron` and `art`.
    pub project: PathBuf,
    /// Its asset root.
    pub assets: PathBuf,
    /// The checkout of the engine its cooker is from, whose own Luau and looks are inputs of what
    /// uses them. Without one, a change to that Luau leaves recipes fresh.
    pub engine: Option<PathBuf>,
}

impl Place {
    /// The place of the project in `dir`, without its engine.
    ///
    /// # Errors
    ///
    /// - As [`Project::read`] fails.
    pub fn of(dir: &Path) -> Result<Self, Failure> {
        let project = Project::read(dir)?;
        Ok(Self {
            assets: project.assets_dir(dir),
            project: dir.to_path_buf(),
            engine: None,
        })
    }

    /// The folder of its recipes.
    pub fn folder(&self) -> PathBuf {
        self.project.join(FOLDER)
    }

    /// Recipe `name`'s file.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: as [`check_name`] fails.
    pub fn recipe(&self, name: &str) -> Result<PathBuf, Failure> {
        check_name(name)?;
        Ok(self.folder().join(format!("{name}.{EXTENSION}")))
    }

    /// Recipe `name`'s stamp.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: as [`check_name`] fails.
    pub fn stamp(&self, name: &str) -> Result<PathBuf, Failure> {
        check_name(name)?;
        Ok(self.folder().join(format!("{name}.{STAMP}")))
    }

    /// Recipe `name` as its file is named: a disk that ignores case finds it by other names too.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: as [`check_name`] fails.
    pub fn spelled(&self, name: &str) -> Result<String, Failure> {
        let held = on_disk(&self.recipe(name)?);
        let held = held.as_ref().and_then(|held| held.file_stem()?.to_str());
        Ok(held.unwrap_or(name).to_owned())
    }

    /// An asset at `path` from the asset root.
    pub fn asset(&self, path: &str) -> PathBuf {
        self.assets.join(path)
    }

    /// The names of its recipes, sorted.
    ///
    /// # Errors
    ///
    /// - `recipe.read`: the folder exists and can't be read.
    pub fn names(&self) -> Result<Vec<String>, Failure> {
        self.files(EXTENSION)
    }

    /// The names of the files of `extension` in the recipes' folder, sorted.
    fn files(&self, extension: &str) -> Result<Vec<String>, Failure> {
        let folder = self.folder();
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                let message = format!("can't read {}: {error}", folder.display());
                return Err(Failure::new(codes::RECIPE_READ, message));
            }
        };
        let mut names: Vec<String> = (entries.flatten())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|its| its == extension))
            .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
            .filter(|name| check_name(name).is_ok())
            .collect();
        names.sort();
        Ok(names)
    }

    /// The inputs that the recipe itself says, with the recipe first.
    ///
    /// The rest are its steps with what they use and the source assets they name, the models it bakes
    /// with the files a glTF one names, its look, and its drawings with the looks, kits and bases they
    /// take. Paths use `/` from the project, and the engine's own files are by name after [`OWN`].
    /// What a model runs is known once it has run, so the stamp holds it ([`Stamp::changed`]).
    pub fn inputs(&self, name: &str, recipe: &Recipe) -> Vec<String> {
        let mut inputs = vec![format!("{FOLDER}/{name}.{EXTENSION}")];
        let outputs = recipe.outputs();
        if let Some(craft) = &recipe.craft {
            inputs.push(format!("{FOLDER}/{}", craft.steps));
            inputs.extend(craft.uses.iter().map(|path| format!("{FOLDER}/{path}")));
            let steps = fs::read_to_string(self.folder().join(&craft.steps)).unwrap_or_default();
            let read = named_in(&steps, "{source_assets}", &self.assets);
            let read = read.iter().filter(|file| {
                let path = file.strip_prefix(&self.assets).unwrap_or(file);
                !outputs.iter().any(|output| output == path)
            });
            inputs.extend(read.map(|file| self.shown(file)));
        }
        if let Some(bake) = &recipe.bake {
            for model in &bake.models {
                let file = self.model(model);
                inputs.push(self.shown(&file));
                if !file.extension().is_some_and(|extension| extension == MODEL) {
                    let named = crate::lint::files(&file);
                    inputs.extend(named.iter().map(|file| self.shown(file)));
                }
            }
            inputs.extend(self.look(&bake.look));
            // An engine of another place, or none, can't be told by it.
            let baker = format!("{OWN}{BAKER}");
            if self.engine.is_some() && self.file(&baker).is_file() {
                inputs.push(baker);
            }
        }
        // Drawings take only earlier stages' exact outputs from the private build folder.
        let mut staged: BTreeSet<_> = recipe
            .bake
            .iter()
            .flat_map(Bake::required_outputs)
            .collect();
        for draw in &recipe.draw {
            inputs.push(format!("{FOLDER}/{}", draw.file));
            // One that doesn't read fails its build, which its own file's next save runs again.
            let Ok(drawing) = Drawing::read(&self.folder().join(&draw.file)) else {
                continue;
            };
            inputs.extend(drawing.look.as_ref().and_then(|look| self.look(look)));
            let uses = drawing
                .uses()
                .into_iter()
                .filter(|path| !staged.contains(Path::new(path)));
            inputs.extend(uses.filter_map(|path| match path.starts_with(OWN) {
                true => Some(path),
                false => {
                    let file = self.asset(&path);
                    file.is_file().then(|| self.shown(&file))
                }
            }));
            staged.extend(sheet_files(&draw.sheet));
        }
        // Two stages can read one file, such as the look.
        let mut seen = BTreeSet::new();
        inputs.retain(|input| seen.insert(input.clone()));
        inputs
    }

    /// The look `name` as an input: the project's file, else the engine's own. `None` for one there
    /// isn't, which fails its build.
    fn look(&self, name: &str) -> Option<String> {
        let file = self.assets.join(Look::FOLDER).join(format!("{name}.ron"));
        match file.is_file() {
            true => Some(self.shown(&file)),
            false => Look::built_in(name).map(|_| format!("{OWN}{name}.ron")),
        }
    }

    /// Every file a save of which can change what the recipe makes: its [`inputs`](Self::inputs), the
    /// modules its models require, and those files of its stamp that are still there.
    pub fn known(&self, name: &str, recipe: &Recipe) -> Vec<String> {
        let mut known = self.inputs(name, recipe);
        let mut seen: BTreeSet<String> = known.iter().cloned().collect();
        let models = recipe.bake.iter().flat_map(|bake| &bake.models);
        let models = models.map(|model| self.model(model));
        let models = models.filter(|file| file.extension().is_some_and(|it| it == MODEL));
        let modules: Vec<_> = models.flat_map(|file| required(&file)).collect();
        let modules = modules.iter().map(|module| self.shown(module));
        // A damaged stamp fails the build that needs it.
        let stamp = Stamp::read(self, name).ok().flatten().unwrap_or_default();
        let stamped = stamp.inputs.into_keys();
        let there = |input: &String| matches!(self.now(input), Ok(Some(_)));
        known.extend(
            modules
                .chain(stamped.filter(there))
                .filter(|it| seen.insert(it.clone())),
        );
        known
    }

    /// Where the model `path` of a bake is: a `.model` file beside the recipes, as drawings
    /// are, if one is there, else in the asset root.
    pub fn model(&self, path: &str) -> PathBuf {
        let own = self.folder().join(path);
        match path.ends_with(&format!(".{MODEL}")) && own.is_file() {
            true => own,
            false => self.asset(path),
        }
    }

    /// Reads a recipe and hashes the files [`known`](Self::known) to change it.
    ///
    /// # Errors
    ///
    /// - As [`Recipe::read`] and [`Stamp::hashes`] fail.
    pub fn build_inputs(&self, name: &str) -> Result<(Recipe, BTreeMap<String, String>), Failure> {
        let (recipe, source) = Recipe::read_source(&self.recipe(name)?)?;
        let files = self.known(name, &recipe);
        let (file, rest) = files.split_first().expect("the recipe is its first input");
        let mut hashes = Stamp::hashes(self, rest)?;
        // A save after parsing must leave the build stale, even if only a bake option changed.
        hashes.insert(file.clone(), gg_sha256::sha256(source.as_bytes()));
        Ok((recipe, hashes))
    }

    /// What the stamp of a build holds as its inputs: of `known`, as they were when it started, those the
    /// recipe itself says, and the files `read` that its models ran, by path or name, as they ran.
    pub fn stamped(
        &self,
        name: &str,
        recipe: &Recipe,
        mut known: BTreeMap<String, String>,
        read: BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let said = self.inputs(name, recipe);
        known.retain(|input, _| said.contains(input));
        known.extend(
            read.into_iter()
                .map(|(file, hash)| match file.starts_with(OWN) {
                    true => (file, hash),
                    false => (self.shown(Path::new(&file)), hash),
                }),
        );
        known
    }

    /// `path` from the project's folder, with `/`: outside it, by the folders up to it. One on another
    /// drive is whole.
    pub fn shown(&self, path: &Path) -> String {
        let whole = |path: &Path| match std::path::absolute(path) {
            Ok(whole) => plain(&whole),
            Err(_) => plain(path),
        };
        let (project, file) = (whole(&self.project), whole(path));
        let shared = (project.components().zip(file.components()))
            .take_while(|(ours, its)| ours == its)
            .count();
        let up = match shared {
            0 => 0,
            shared => project.components().count() - shared,
        };
        let down = file.components().skip(shared);
        let down = down.map(|part| part.as_os_str().to_string_lossy().into_owned());
        let parts = std::iter::repeat_n("..".to_owned(), up).chain(down);
        parts.collect::<Vec<_>>().join("/")
    }

    /// The output at `path` from the asset root, as [`shown`](Self::shown) gives it, in its folders as
    /// the disk names them. One that ignores case keeps a folder's name whatever a recipe calls it.
    pub fn output(&self, path: &Path) -> String {
        let mut folder = self.assets.clone();
        for part in path.parent().into_iter().flat_map(Path::components) {
            let said = folder.join(part);
            let held = on_disk(&said);
            match held.as_ref().and_then(|held| held.file_name()) {
                Some(name) => folder.push(name),
                None => folder = said,
            }
        }
        self.shown(&folder.join(path.file_name().unwrap_or_default()))
    }

    /// The file of an input or output, as [`inputs`](Self::inputs) names it. A drawing's kit has none,
    /// because gg holds it.
    pub fn file(&self, shown: &str) -> PathBuf {
        let (Some(own), Some(engine)) = (shown.strip_prefix(OWN), &self.engine) else {
            return self.project.join(shown);
        };
        if own == BAKER {
            return engine.join(BAKED);
        }
        if own.ends_with(".ron") {
            return engine.join(LOOKS).join(own);
        }
        let modules = engine.join(MODULES);
        let file = format!("{own}.luau");
        match modules.join(BODIES).join(&file) {
            body if body.is_file() => body,
            _ => modules.join(file),
        }
    }

    /// The hash of an input or output as it is now, or `None` for one that's gone.
    ///
    /// # Errors
    ///
    /// - As [`hash_if_present`] fails.
    pub fn now(&self, shown: &str) -> Result<Option<String>, Failure> {
        let own = shown.strip_prefix(OWN);
        // What gg itself holds, which is what drew.
        let held = own.and_then(|own| match own.strip_suffix(".ron") {
            Some(look) if self.engine.is_none() => {
                let look = Look::BUILT_IN.iter().find(|(name, _)| *name == look);
                look.map(|(_, text)| *text)
            }
            _ => crate::draw::kit(own),
        });
        match held {
            Some(text) => Ok(Some(gg_sha256::sha256(text.as_bytes()))),
            None => hash_if_present(&self.file(shown)),
        }
    }

    /// What recipes other than `name` write.
    ///
    /// # Errors
    ///
    /// - As [`names`](Self::names) and [`Stamp::read`] fail.
    pub fn others(&self, name: &str) -> Result<Others, Failure> {
        let mut others = Others::default();
        for other in self.names()?.iter().filter(|other| *other != name) {
            match self.recipe(other).and_then(|file| Recipe::read(&file)) {
                Ok(recipe) => {
                    for path in recipe.outputs() {
                        let said = self.output(&path);
                        if AssetKind::of(&path).is_some() {
                            let id = format!("{said}.{}", Meta::EXTENSION);
                            others.outputs.insert(id);
                        }
                        others.outputs.insert(said);
                    }
                }
                Err(failure) => others.unread = Some(failure),
            }
            let stamp = Stamp::read(self, other)?.unwrap_or_default();
            others.outputs.extend(stamp.outputs.into_keys());
        }
        Ok(others)
    }

    /// Which of `others` is the output `shown` by another name: on a disk that ignores case, one that
    /// differs from it only in case.
    pub fn alias<'a>(
        &self,
        shown: &str,
        others: impl IntoIterator<Item = &'a String>,
    ) -> Option<&'a String> {
        let file = on_disk(&self.file(shown))?;
        let mut others = others.into_iter().filter(|other| *other != shown);
        others.find(|other| on_disk(&self.file(other)).as_ref() == Some(&file))
    }

    /// The names of the stamps whose recipes are gone, sorted.
    ///
    /// # Errors
    ///
    /// - As [`names`](Self::names) fails.
    pub fn orphans(&self) -> Result<Vec<String>, Failure> {
        let recipes = self.names()?;
        let stamp = |name: &String| format!("{FOLDER}/{name}.{STAMP}");
        let theirs: Vec<_> = recipes.iter().map(stamp).collect();
        let mut stamps = self.files(STAMP)?;
        stamps.retain(|name| {
            let its = stamp(name);
            !theirs.contains(&its) && self.alias(&its, &theirs).is_none()
        });
        Ok(stamps)
    }
}

/// What the recipes other than one write, as [`Place::others`] finds it.
#[derive(Clone, Debug, Default)]
pub struct Others {
    /// The files a recipe says with their ID files, and those its stamp holds, as [`Place::shown`]
    /// gives them.
    pub outputs: BTreeSet<String>,
    /// Why one of them doesn't read, which may write any file.
    pub unread: Option<Failure>,
}

impl Others {
    /// Whether one that reads writes `shown`, by that name or another of the same file.
    pub fn write(&self, place: &Place, shown: &str) -> bool {
        self.outputs.contains(shown) || place.alias(shown, &self.outputs).is_some()
    }
}

/// What a recipe was last built from and wrote: each file's SHA-256 by its path from the
/// project's folder, and by name for the engine's own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub inputs: BTreeMap<String, String>,
    pub outputs: BTreeMap<String, String>,
    /// What its build found wrong in the art.
    #[serde(default, skip_serializing_if = "Found::is_empty")]
    pub found: Found,
    /// What scenes and prefabs showed of its sheets by numbers that a new layout gave to other art, until
    /// a build finds them seen to. [`standing`](crate::cells::standing) tells which are left.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
}

/// What a build found wrong in the art it made, in short: a drawing can have hundreds of findings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Found {
    /// How many findings there are of each code.
    pub counts: BTreeMap<String, usize>,
    /// Up to 4 of them whole: [`FAULTS`] first, then one of each code before a second.
    pub findings: Vec<Value>,
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    /// `findings` in short, each with its `code`.
    pub fn of(findings: &[Value]) -> Self {
        let mut counts = BTreeMap::new();
        let mut ordered: Vec<_> = (findings.iter())
            .map(|finding| {
                let code = finding["code"].as_str().unwrap_or("art");
                let count: &mut usize = counts.entry(code.to_owned()).or_default();
                *count += 1;
                (!FAULTS.contains(&code), *count, finding)
            })
            .collect();
        ordered.sort_by_key(|(leaves, nth, _)| (*leaves, *nth));
        let few = ordered.into_iter().take(FEW);
        Self {
            findings: few.map(|(.., finding)| finding.clone()).collect(),
            counts,
        }
    }

    /// It with `findings` of [`FAULTS`] too, which come first.
    #[must_use]
    pub fn and(mut self, findings: &[Value]) -> Self {
        let more = Self::of(findings);
        for (code, count) in more.counts {
            *self.counts.entry(code).or_default() += count;
        }
        self.findings.splice(..0, more.findings);
        self.findings.truncate(FEW);
        self
    }

    /// Its [`FAULTS`], each code with how many.
    pub fn faults(&self) -> impl Iterator<Item = (&String, usize)> {
        let faults = |code: &str| FAULTS.contains(&code);
        let counts = self.counts.iter().filter(move |(code, _)| faults(code));
        counts.map(|(code, count)| (code, *count))
    }
}

impl Stamp {
    /// The hashes of `files`, paths from `place`'s project folder.
    ///
    /// # Errors
    ///
    /// - `recipe.missing`: a file can't be read.
    pub fn hashes(place: &Place, files: &[String]) -> Result<BTreeMap<String, String>, Failure> {
        let mut hashes = BTreeMap::new();
        for shown in files {
            let now = place.now(shown)?.ok_or_else(|| {
                let message = format!("can't read {}: it's gone", place.file(shown).display());
                Failure::new(codes::RECIPE_MISSING, message)
            })?;
            hashes.insert(shown.clone(), now);
        }
        Ok(hashes)
    }

    /// The inputs of `recipe`, called `name`, that changed, came or went since it. A model's modules can
    /// only come with a change to a file it holds.
    ///
    /// Without the engine, what a model uses of its Luau can't be told.
    pub fn changed(&self, place: &Place, name: &str, recipe: &Recipe) -> Vec<String> {
        let said = place.inputs(name, recipe).into_iter();
        let came = said.filter(|input| !self.inputs.contains_key(input));
        let told =
            |input: &str| place.engine.is_some() || !input.starts_with(OWN) || input.contains('.');
        let held = self.inputs.iter().filter(|(input, _)| told(input));
        let gone =
            held.filter(|(input, was)| place.now(input).ok().flatten().as_ref() != Some(*was));
        came.chain(gone.map(|(input, _)| input.clone())).collect()
    }

    /// Whether it's of a build from `known`, as [`Place::build_inputs`] gave them, though a build finds
    /// which of them it takes.
    pub fn is_of(&self, known: &BTreeMap<String, String>) -> bool {
        let same = |(input, hash)| self.inputs.get(input).is_none_or(|was| was == hash);
        known.iter().all(same)
    }

    /// Reads the stamp or returns `None` if it's absent.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: as [`check_name`] fails.
    /// - `recipe.read`: the stamp can't be read or is damaged.
    pub fn read(place: &Place, name: &str) -> Result<Option<Self>, Failure> {
        let path = place.stamp(name)?;
        match fs::read(&path) {
            Ok(bytes) => Self::parse(&path, &bytes).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(read_error(&path, &error)),
        }
    }

    /// A damaged stamp can't tell which outputs are safe to replace.
    fn parse(path: &Path, bytes: &[u8]) -> Result<Self, Failure> {
        let bad = |reason: &str| {
            let message = format!(
                "can't read the stamp {}: {reason}. Restore it or move it aside after checking \
                 the outputs",
                path.display()
            );
            Failure::new(codes::RECIPE_READ, message)
        };
        let stamp: Self = serde_json::from_slice(bytes).map_err(|error| bad(&error.to_string()))?;
        if stamp.outputs.is_empty() {
            return Err(bad("no outputs"));
        }
        let inputs = stamp.inputs.iter().map(|it| (it, is_input(it.0)));
        let outputs = stamp.outputs.iter().map(|it| (it, is_recipe_path(it.0)));
        for ((file, hash), safe) in inputs.chain(outputs) {
            if !safe {
                return Err(bad(&format!("invalid path {file:?}")));
            }
            if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(bad(&format!("invalid hash for {file:?}")));
            }
        }
        Ok(stamp)
    }

    fn text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("a stamp serializes");
        text.push('\n');
        text
    }

    /// Replaces recipe `name`'s stamp in one rename.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`: as [`check_name`] fails.
    /// - `recipe.write`: it can't be written.
    pub fn write(&self, place: &Place, name: &str) -> Result<(), Failure> {
        let path = place.stamp(name)?;
        let failed = |error: io::Error| {
            let message = format!("can't write {}: {error}", path.display());
            Failure::new(codes::RECIPE_WRITE, message)
        };
        let nonce = gg_api::nonce().map_err(failed)?;
        let temp = path.with_file_name(format!(".stamp-{}.tmp", &nonce[..16]));
        let mut file = File::create_new(&temp).map_err(failed)?;
        let written = file
            .write_all(self.text().as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        let written = written.and_then(|()| respell(&path));
        if let Err(error) = written.and_then(|()| fs::rename(&temp, &path)) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "return the write error even if the temporary file remains"
            )]
            let _ = fs::remove_file(&temp);
            return Err(failed(error));
        }
        Ok(())
    }
}

/// The file or folder at `path` as its disk names it, or `None` if there's none. A link is `None` too,
/// as it's a file of its own.
fn on_disk(path: &Path) -> Option<PathBuf> {
    let held = (!path.is_symlink()).then(|| fs::canonicalize(path));
    held?.ok()
}

/// Names the file at `path` as `path` does. A disk that ignores case keeps the name of a file that
/// another replaces.
pub fn respell(path: &Path) -> io::Result<()> {
    match on_disk(path) {
        Some(held) if held.file_name() != path.file_name() => fs::rename(held, path),
        _ => Ok(()),
    }
}

fn read_error(path: &Path, error: &io::Error) -> Failure {
    let message = format!("can't read {}: {error}", path.display());
    Failure::new(codes::RECIPE_READ, message)
}

/// The SHA-256 of the file at `path`, in hex.
///
/// # Errors
///
/// - `recipe.missing`: it can't be read.
pub fn hash(path: &Path) -> Result<String, Failure> {
    hash_file(path).map_err(|error| {
        let message = format!("can't read {}: {error}", path.display());
        Failure::new(codes::RECIPE_MISSING, message)
    })
}

/// The file's hash, or `None` if it's absent.
///
/// # Errors
///
/// - `recipe.read`: the file can't be read for any other reason.
pub fn hash_if_present(path: &Path) -> Result<Option<String>, Failure> {
    match hash_file(path) {
        Ok(hash) => Ok(Some(hash)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(read_error(path, &error)),
    }
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = gg_sha256::Hasher::new();
    let mut buf = [0u8; 64 << 10];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(gg_sha256::hex(&hasher.finalize()))
}

/// Whether a recipe's outputs are what its inputs make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum State {
    /// Built from its inputs as they are, and its outputs as it wrote them.
    Fresh,
    /// Never built: it has no stamp.
    Unbuilt,
    /// Its recipe is gone, and these files that it wrote are left. No other recipe that reads writes
    /// them.
    Orphaned { outputs: Vec<String> },
    /// Inputs changed, came or went since it was built. The engine's own are by name, as `gg:biped`.
    Stale { changed: Vec<String> },
    /// Outputs it wrote are gone.
    Missing { outputs: Vec<String> },
    /// Outputs changed since it wrote them, by hand or by another tool. A build overwrites them
    /// only when forced.
    Edited { outputs: Vec<String> },
}

/// Recipe `name`'s state in `place`.
///
/// # Errors
///
/// - `recipe.bad`: as [`check_name`] fails.
/// - As [`Recipe::read`], [`Stamp::read`] and [`hash_if_present`] fail.
pub fn status(place: &Place, name: &str) -> Result<State, Failure> {
    let file = place.recipe(name)?;
    let stamp = Stamp::read(place, name)?;
    if let Some(stamp) = &stamp
        && !file.exists()
    {
        let others = place.others(name)?;
        let left = stamp
            .outputs
            .keys()
            .filter(|output| place.file(output).exists() && !others.write(place, output));
        let outputs = left.cloned().collect();
        return Ok(State::Orphaned { outputs });
    }
    let recipe = Recipe::read(&file)?;
    let Some(stamp) = stamp else {
        return Ok(State::Unbuilt);
    };
    let (mut missing, mut edited) = (Vec::new(), Vec::new());
    for (output, was) in &stamp.outputs {
        match hash_if_present(&place.file(output))? {
            Some(now) if now == *was => {}
            Some(_) => edited.push(output.clone()),
            None => missing.push(output.clone()),
        }
    }
    if !edited.is_empty() {
        return Ok(State::Edited { outputs: edited });
    }
    let changed = stamp.changed(place, name, &recipe);
    if !changed.is_empty() {
        return Ok(State::Stale { changed });
    }
    if !missing.is_empty() {
        return Ok(State::Missing { outputs: missing });
    }
    Ok(State::Fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROCK: &str = r#"(
        // A stump baked, and a rock painted.
        craft: Some((
            app: "photocraft",
            steps: "rock.json",
            writes: ["icons/rock.png"],
        )),
        bake: Some((
            models: ["models/stump.glb"],
            sheet: "sprites/rocks",
            look: "oblique",
            frame: Tile(1.0),
            gutter: 2,
        )),
    )"#;

    fn place(test: &str) -> Place {
        let dir = std::env::temp_dir().join(format!("gg-art-recipe-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(FOLDER)).expect("a project");
        fs::create_dir_all(dir.join("models")).expect("a folder for models");
        fs::create_dir_all(dir.join("icons")).expect("a folder for pictures");
        Place {
            assets: dir.clone(),
            project: dir,
            engine: None,
        }
    }

    #[test]
    fn a_recipe_reads_with_its_defaults() {
        let recipe: Recipe = ron::from_str(ROCK).expect("reads");
        recipe.check().expect("checks");
        let bake = recipe.bake.as_ref().expect("a bake");
        assert_eq!(bake.frame, Frame::Tile(1.0));
        assert!(bake.shadow);
        assert_eq!(bake.directions, None);
        let craft = recipe.craft.as_ref().expect("steps");
        assert!(craft.uses.is_empty());
    }

    const POTION: &str = r##"(
        craft: Some((
            app: "photocraft",
            steps: "potion.json",
            writes: ["icons/potion.png"],
            uses: ["refs/glass.png"],
        )),
        pixel: Some((
            pictures: ["icons/potion.png"],
            colors: Some(16),
            outline: Some("#16111a"),
        )),
    )"##;

    /// A `.model` file bakes from beside its recipe, and a save of a module that it requires, or that
    /// module does, has a watcher build it, though no build has said yet what it runs.
    #[test]
    fn a_model_files_modules_are_known() {
        let place = place("modules");
        let write = |file: &str, text: &str| {
            let path = place.folder().join(file);
            fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            fs::write(path, text).expect("written");
        };
        write(
            "foes/bat.model",
            "local kit = require('../kit.v2')\nrequire(kit.other)\nreturn kit.bat",
        );
        write(
            "kit.v2.luau",
            "local paint = require \"./shared/paint.luau\"\nreturn {}",
        );
        write("shared/paint.luau", "return {}");
        let recipe = r#"(bake: Some((models: ["foes/bat.model", "models/box.glb"],
            sheet: "textures/bat", look: "side")))"#;
        write("bat.art", recipe);
        let read = Recipe::read(&place.recipe("bat").expect("a path")).expect("a recipe");
        let known = [
            "art/bat.art",
            "art/foes/bat.model",
            "models/box.glb",
            "gg:side.ron",
            "art/kit.v2.luau",
            "art/shared/paint.luau",
        ];
        assert_eq!(place.known("bat", &read), known);
        assert_eq!(place.inputs("bat", &read), known[..4]);
    }

    /// The files a glTF model names, the look built in, the assets that steps name and a kit outside
    /// the project are inputs too, and a stamp of them reads back.
    #[test]
    fn what_a_recipe_reads_is_all_in_its_stamp() {
        let place = place("reads");
        let write = |path: PathBuf, text: &str| {
            fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            fs::write(path, text).expect("written");
        };
        let gltf = r#"{"buffers": [{"uri": "box%201.bin"}, {"uri": "data:,"}], "images": [{"uri": "red.png"}]}"#;
        write(place.asset("models/box.gltf"), gltf);
        for file in [
            "models/box 1.bin",
            "models/red.png",
            "icons/glass.png",
            "icons/out.png",
        ] {
            write(place.asset(file), "first");
        }
        let steps = r#"[{"tool": "open", "args": {"path": "{source_assets}/icons/glass.png"}},
            {"tool": "run", "args": {"text": "paint('{source_assets}/icons/out.png')"}}]"#;
        write(place.folder().join("steps.json"), steps);
        let shared = place.project.with_extension("shared").join("kit.px");
        let kit = r##"(size: (1, 1), palette: {'k': "#000000"}, parts: {"dot": "k"})"##;
        write(shared.clone(), kit);
        let up = shared
            .parent()
            .and_then(Path::file_name)
            .expect("a folder")
            .to_string_lossy();
        let px = format!(
            r#"(uses: ["../../{up}/kit.px", "gg:tiny"], size: (1, 1), frames: {{"dot": [(part: "dot")]}})"#
        );
        write(place.folder().join("dot.px"), &px);
        let recipe = r#"(
            bake: Some((models: ["models/box.gltf"], sheet: "box", look: "side")),
            draw: [(file: "dot.px", sheet: "dot")],
            craft: Some((app: "photocraft", steps: "steps.json", writes: ["icons/out.png"])),
        )"#;
        write(place.recipe("box").expect("a path"), recipe);
        let (read, inputs) = place.build_inputs("box").expect("inputs");
        let kit = format!("../{up}/kit.px");
        for input in [
            "models/box 1.bin",
            "models/red.png",
            "icons/glass.png",
            "gg:side.ron",
            "gg:tiny.px",
            &kit,
        ] {
            assert!(inputs.contains_key(input), "{input}: {:?}", inputs.keys());
        }
        assert!(!inputs.contains_key("icons/out.png"), "its own output");
        // Drawn by the kit gg holds, whatever a checkout's says.
        let tiny = include_str!("kits/tiny.px");
        assert_eq!(inputs["gg:tiny.px"], gg_sha256::sha256(tiny.as_bytes()));
        let outputs = Stamp::hashes(&place, &["icons/out.png".to_owned()]).expect("hashed");
        let stamp = Stamp {
            inputs,
            outputs,
            ..Stamp::default()
        };
        stamp.write(&place, "box").expect("written");
        assert_eq!(status(&place, "box"), Ok(State::Fresh));
        for (file, input) in [
            (place.asset("models/box 1.bin"), "models/box 1.bin"),
            (place.asset("icons/glass.png"), "icons/glass.png"),
            (shared.clone(), kit.as_str()),
        ] {
            let before = fs::read(&file).expect("read");
            fs::write(&file, [&before[..], b" "].concat()).expect("an edit");
            assert_eq!(stamp.changed(&place, "box", &read), [input]);
            fs::write(&file, before).expect("undone");
        }
        // A look of the project's own takes the built-in one's place.
        write(place.asset("looks/side.ron"), "()");
        assert_eq!(stamp.changed(&place, "box", &read), ["looks/side.ron"]);
        let _ = fs::remove_dir_all(&place.project);
        let _ = fs::remove_dir_all(shared.parent().expect("a folder"));
    }

    /// A stamp keeps findings in short: how many of each, those never left first, then one of each.
    #[test]
    fn findings_are_kept_in_short() {
        let codes = ["a", "a", "a", "b", "px.corners", "a"];
        let findings = codes.map(|code| serde_json::json!({"code": code}));
        let found = Found::of(&findings);
        assert_eq!((found.counts["a"], found.counts["b"]), (4, 1));
        let kept = found.findings.iter().map(|it| it["code"].as_str());
        assert!(kept.eq(["px.corners", "a", "b", "a"].map(Some)));
    }

    /// A change to the engine's own Luau makes stale what a build said it ran, and nothing else.
    #[test]
    fn the_engines_bodies_are_inputs_of_the_models_that_ran_them() {
        let mut place = place("engine");
        let engine = place.project.join("engine");
        let module = |name: &str| engine.join(MODULES).join(name);
        let write = |path: PathBuf, text: &str| {
            fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            fs::write(path, text).expect("written");
        };
        for name in ["bodies/biped", "bodies/blob", "bodies/kit", "flat"] {
            write(module(&format!("{name}.luau")), "return 1");
        }
        let art = place.folder();
        write(
            art.join("hero.model"),
            "-- A flat hat.\nreturn require('./made')",
        );
        write(art.join("made.luau"), "return gg['bi' .. 'ped']{}");
        write(art.join("sign.model"), "K.flat = gg.box()");
        write(place.asset("out.png"), "drawn");
        place.engine = Some(engine.clone());
        let ran = |files: &[(&str, &str)]| -> BTreeMap<String, String> {
            let hashed = files.iter().map(|(file, text)| {
                let file = match file.starts_with(OWN) {
                    true => (*file).to_owned(),
                    false => art.join(file).to_string_lossy().into_owned(),
                };
                (file, gg_sha256::sha256(text.as_bytes()))
            });
            hashed.collect()
        };
        for (name, read) in [
            (
                "hero",
                ran(&[
                    ("made.luau", "return gg['bi' .. 'ped']{}"),
                    ("gg:biped", "return 1"),
                    ("gg:kit", "return 1"),
                ]),
            ),
            ("sign", ran(&[("sign.model", "K.flat = gg.box()")])),
        ] {
            let recipe = format!(
                r#"(bake: Some((models: ["{name}.model"], sheet: "{name}", look: "none")))"#
            );
            write(art.join(format!("{name}.art")), &recipe);
            let (read_as, known) = place.build_inputs(name).expect("inputs");
            let inputs = place.stamped(name, &read_as, known, read);
            let outputs = Stamp::hashes(&place, &["out.png".to_owned()]).expect("hashes");
            let found = Found::default();
            let stamp = Stamp {
                inputs,
                outputs,
                found,
                ..Stamp::default()
            };
            stamp.write(&place, name).expect("written");
        }
        let state = |place: &Place, name| status(place, name).expect("a state");
        let stale = |changed: &[&str]| State::Stale {
            changed: changed.iter().map(ToString::to_string).collect(),
        };
        for (changed, hero, sign) in [
            ("bodies/blob.luau", State::Fresh, State::Fresh),
            ("bodies/biped.luau", stale(&["gg:biped"]), State::Fresh),
            ("flat.luau", stale(&["gg:biped"]), State::Fresh),
            (
                "bodies/kit.luau",
                stale(&["gg:biped", "gg:kit"]),
                State::Fresh,
            ),
        ] {
            write(module(changed), "return 2");
            assert_eq!(state(&place, "hero"), hero, "{changed}");
            assert_eq!(state(&place, "sign"), sign, "{changed}");
        }
        // A change to what bakes, by the picture it's held to, makes every bake stale.
        let stamp = Stamp::read(&place, "sign")
            .expect("reads")
            .expect("a stamp");
        assert!(!stamp.inputs.contains_key("gg:baker"), "no picture then");
        write(engine.join(BAKED), "a picture");
        assert_eq!(state(&place, "sign"), stale(&["gg:baker"]));
        place.engine = None;
        assert_eq!(state(&place, "hero"), State::Fresh, "nothing to tell by");
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn drawings_depend_on_external_sheets_even_when_their_names_start_alike() {
        let place = place("draw-sheets");
        let mut recipe: Recipe = ron::from_str(ROCK).unwrap();
        recipe.bake.as_mut().unwrap().sheet = "hero".into();
        for (sheet, base) in [
            ("pose", "hero"),
            ("card", "pose"),
            ("other", "hero.alt"),
            ("lit", "hero.glow"),
        ] {
            let file = format!("{sheet}.px");
            fs::write(place.folder().join(&file), format!(r#"(base: "{base}")"#)).unwrap();
            recipe.draw.push(Draw {
                file,
                sheet: sheet.into(),
            });
            for ext in ["png", "sheet"] {
                fs::write(place.asset(&format!("{base}.{ext}")), "picture").unwrap();
            }
        }
        let inputs = place.inputs("hero", &recipe);
        let sheets: Vec<_> = inputs
            .iter()
            .filter(|file| file.ends_with(".png") || file.ends_with(".sheet"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            sheets,
            [
                "hero.alt.sheet",
                "hero.alt.png",
                "hero.glow.sheet",
                "hero.glow.png"
            ]
        );
        fs::remove_dir_all(place.project).unwrap();
    }

    #[test]
    fn a_craft_and_pixel_recipe_reads() {
        let recipe: Recipe = ron::from_str(POTION).expect("reads");
        recipe.check().expect("checks");
        let pixel = recipe.pixel.as_ref().expect("passes");
        assert_eq!(pixel.passes().alpha, Some(128));
        assert!(pixel.exact);
        let place = place("potion");
        assert_eq!(
            place.inputs("potion", &recipe),
            ["art/potion.art", "art/potion.json", "art/refs/glass.png"]
        );
        let _ = fs::remove_dir_all(&place.project);
        // A picture no stage writes, an app that isn't one, and passes that don't check.
        for wrong in [
            POTION.replace(
                "pictures: [\"icons/potion.png\"]",
                "pictures: [\"icons/other.png\"]",
            ),
            POTION.replace("\"photocraft\"", "\"krita\""),
            POTION.replace("Some(16)", "Some(0)"),
            POTION.replace("#16111a", "dark"),
        ] {
            let recipe: Recipe = ron::from_str(&wrong).expect("reads");
            assert_eq!(
                recipe.check().expect_err(&wrong).code,
                codes::RECIPE_BAD.as_str()
            );
        }
    }

    #[test]
    fn recipes_stay_inside_their_folders() {
        for wrong in ["../rock.json", "/rock.json", ""] {
            let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
            recipe.craft.as_mut().expect("steps").steps = wrong.to_owned();
            assert_eq!(
                recipe.check().expect_err("refused").code,
                codes::RECIPE_BAD.as_str(),
                "{wrong}"
            );
        }
        let none = Recipe {
            bake: None,
            draw: Vec::new(),
            craft: None,
            pixel: None,
        };
        assert_eq!(
            none.check().expect_err("refused").code,
            codes::RECIPE_BAD.as_str()
        );
    }

    #[test]
    fn stamps_tell_fresh_stale_missing_and_edited() {
        let place = place("states");
        fs::write(place.recipe("rock").expect("valid"), ROCK).expect("the recipe");
        fs::write(place.folder().join("rock.json"), "[]").expect("the steps");
        fs::write(place.asset("models/stump.glb"), "stump").expect("a model");
        assert_eq!(status(&place, "rock"), Ok(State::Unbuilt));
        assert_eq!(place.names(), Ok(vec!["rock".to_owned()]));

        let (recipe, hashes) = place.build_inputs("rock").expect("ready to build");
        let inputs = place.inputs("rock", &recipe);
        assert_eq!(
            inputs,
            [
                "art/rock.art",
                "art/rock.json",
                "models/stump.glb",
                "gg:oblique.ron"
            ]
        );
        // An option changes while the bake is running, with the same files on both sides.
        let file = place.recipe("rock").expect("valid");
        fs::write(&file, ROCK.replace("gutter: 2", "gutter: 3")).expect("save");
        fs::write(place.asset("icons/rock.png"), "rock").expect("an output");
        let stamp = Stamp {
            inputs: hashes,
            outputs: Stamp::hashes(&place, &["icons/rock.png".to_owned()]).expect("hashed"),
            ..Stamp::default()
        };
        stamp.write(&place, "rock").expect("written");
        assert_eq!(Stamp::read(&place, "rock"), Ok(Some(stamp)));
        assert_eq!(
            status(&place, "rock"),
            Ok(State::Stale {
                changed: vec!["art/rock.art".to_owned()]
            })
        );
        fs::write(file, ROCK).expect("undo");
        assert_eq!(status(&place, "rock"), Ok(State::Fresh));

        fs::write(place.folder().join("rock.json"), "[] ").expect("an edit");
        let stale = State::Stale {
            changed: vec!["art/rock.json".to_owned()],
        };
        assert_eq!(status(&place, "rock"), Ok(stale));
        fs::write(place.asset("icons/rock.png"), "painted").expect("an edit");
        let edited = State::Edited {
            outputs: vec!["icons/rock.png".to_owned()],
        };
        assert_eq!(status(&place, "rock"), Ok(edited));
        fs::remove_file(place.asset("icons/rock.png")).expect("removed");
        fs::write(place.folder().join("rock.json"), "[]").expect("undone");
        let missing = State::Missing {
            outputs: vec!["icons/rock.png".to_owned()],
        };
        assert_eq!(status(&place, "rock"), Ok(missing));
        fs::create_dir(place.asset("icons/rock.png")).expect("an unreadable output");
        let failure = status(&place, "rock").expect_err("an unreadable output isn't missing");
        assert_eq!(failure.code, codes::RECIPE_READ.as_str());
        assert!(failure.message.contains("rock.png"));
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn an_unreadable_stamp_never_makes_a_recipe_unbuilt() {
        let place = place("damage");
        fs::write(place.recipe("rock").expect("valid"), ROCK).expect("the recipe");
        fs::write(place.asset("icons/rock.png"), "painted").expect("a hand edit");
        let path = place.stamp("rock").expect("valid");
        let refused = || {
            let failure = status(&place, "rock").expect_err("keep the hand edit");
            assert_eq!(failure.code, codes::RECIPE_READ.as_str());
            assert!(failure.message.contains("rock.stamp"));
        };
        for text in [
            "{",
            r#"{"inputs":{},"outputs":{}}"#,
            r#"{"inputs":{},"outputs":{"icons/rock.png":"broken"}}"#,
        ] {
            fs::write(&path, text).expect("a damaged stamp");
            refused();
        }
        fs::remove_file(&path).expect("removed");
        fs::create_dir(&path).expect("an unreadable stamp");
        refused();
        let _ = fs::remove_dir_all(&place.project);
    }

    /// A glTF can name files that Windows forbids, which are read and never written.
    #[test]
    fn a_stamp_reads_back_whatever_a_model_names() {
        let place = place("named");
        let gltf = r#"{"images": [{"uri": "brick%3F.png"}]}"#;
        fs::write(place.asset("models/wall.gltf"), gltf).expect("a model");
        let bake = r#"(bake: Some((models: ["models/wall.gltf"], sheet: "wall", look: "iso")))"#;
        let recipe: Recipe = ron::from_str(bake).expect("reads");
        let hash = gg_sha256::sha256(b"wall");
        let inputs = place.inputs("wall", &recipe);
        assert!(
            inputs.contains(&"models/brick?.png".to_owned()),
            "{inputs:?}"
        );
        let stamp = Stamp {
            inputs: inputs.into_iter().map(|it| (it, hash.clone())).collect(),
            outputs: BTreeMap::from([("wall.png".to_owned(), hash.clone())]),
            ..Stamp::default()
        };
        stamp.write(&place, "wall").expect("written");
        assert_eq!(Stamp::read(&place, "wall"), Ok(Some(stamp)));
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn a_stamp_is_replaced_whole_and_a_failed_rename_leaves_no_temporary_file() {
        let place = place("replace");
        let path = place.stamp("rock").expect("valid");
        fs::write(&path, "old").expect("an older stamp");
        let previous = place.folder().join("previous");
        fs::hard_link(&path, &previous).expect("another name for the old stamp");
        let stamp = Stamp {
            inputs: BTreeMap::new(),
            outputs: BTreeMap::from([("icons/rock.png".to_owned(), gg_sha256::sha256(b"rock"))]),
            ..Stamp::default()
        };
        stamp.write(&place, "rock").expect("replaced");
        assert_eq!(
            fs::read_to_string(&previous).expect("the older stamp"),
            "old"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("the new stamp"),
            stamp.text()
        );
        fs::remove_file(&path).expect("removed");
        fs::create_dir(&path).expect("a directory can't be replaced with a file");
        let failure = stamp.write(&place, "rock").expect_err("rename refused");
        assert_eq!(failure.code, codes::RECIPE_WRITE.as_str());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(place.folder()).expect("listed").count(), 2);
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn recipe_names_reject_traversal_separators_and_control_chars() {
        let place = place("names");
        for ok in ["rock", "hero_idle", "tree-01", "v1.2"] {
            assert!(check_name(ok).is_ok(), "{ok}");
            assert!(place.recipe(ok).is_ok(), "{ok}");
            assert!(place.stamp(ok).is_ok(), "{ok}");
        }
        for wrong in [
            "", ".", "..", "../rock", "a/b", "a\\b", "/rock", "C:rock", "a:b", "a..b", "rock\0",
            "rock\n", "rock\x1f",
        ] {
            assert_eq!(
                check_name(wrong).expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "{wrong:?}"
            );
            assert_eq!(
                place.recipe(wrong).expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "{wrong:?}"
            );
            assert_eq!(
                place.stamp(wrong).expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "{wrong:?}"
            );
            assert_eq!(
                status(&place, wrong).expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "{wrong:?}"
            );
        }
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn bake_directions_and_look_names_are_validated() {
        // Zero directions is refused; positive or None is accepted.
        let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
        recipe.bake.as_mut().expect("a bake").directions = Some(0);
        assert_eq!(
            recipe.check().expect_err("zero directions refused").code,
            codes::RECIPE_BAD.as_str()
        );
        recipe.bake.as_mut().expect("a bake").directions = Some(1);
        recipe.check().expect("positive directions accepted");

        // Look must be a single safe stem without separators, traversal, or Windows hazards.
        for ok in ["iso", "oblique", "top_down-2", "v1.2"] {
            let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
            recipe.bake.as_mut().expect("a bake").look = ok.to_owned();
            recipe.check().unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for wrong in [
            "",
            ".",
            "..",
            "sub/oblique",
            "sub\\oblique",
            "../oblique",
            "a..b",
            "CON",
            "nul.ron",
            "com1",
            "oblique.",
            "oblique ",
            "oblique?",
            "oblique:1",
            "oblique\n",
        ] {
            let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
            recipe.bake.as_mut().expect("a bake").look = wrong.to_owned();
            assert_eq!(
                recipe.check().expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "look {wrong:?}"
            );
        }
    }

    #[test]
    fn recipe_paths_enforce_cross_os_safety() {
        for ok in [
            "models/rock.glb",
            "art/.made/bed.glb",
            "sprites/my prop_01-v2",
            "console/com10.glb",
        ] {
            let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
            recipe.bake.as_mut().expect("a bake").sheet = ok.to_owned();
            recipe.check().unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for wrong in [
            "models\\rock.glb",
            "C:rock.glb",
            "C:/rock.glb",
            "models/CON.glb",
            "models/nul",
            "aux/rock.glb",
            "models/com1.glb",
            "models/lpt0.glb",
            "models/rock.",
            "models/rock ",
            "models./rock.glb",
            "models /rock.glb",
            "models/rock?.glb",
            "models/a<b.glb",
            "models/a>b.glb",
            "models/a|b.glb",
            "models/a*b.glb",
            "models/a\"b.glb",
            "models/rock\0.glb",
            "models/rock\n.glb",
            "models//rock.glb",
            "models/./rock.glb",
            "models/",
        ] {
            let mut recipe: Recipe = ron::from_str(ROCK).expect("reads");
            recipe.craft.as_mut().expect("steps").writes = vec![wrong.to_owned()];
            assert_eq!(
                recipe.check().expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "path {wrong:?}"
            );
        }
        for wrong in ["CON", "nul", "rock.", "rock ", "rock?", "a|b"] {
            assert_eq!(
                check_name(wrong).expect_err(wrong).code,
                codes::RECIPE_BAD.as_str(),
                "name {wrong:?}"
            );
        }
    }
}
