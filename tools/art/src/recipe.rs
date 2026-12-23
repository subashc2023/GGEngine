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
//! tells what's stale without the Craft apps.
//!
//! Paths of drawings and steps are from the recipe's folder. Paths of models, sheets and pictures
//! are from the asset root, with `/` between folders.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read as _, Write as _},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use gg_api::{Failure, Look, Project};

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

/// What names a module of the engine's own Luau in a stamp, before the module's name: `gg:biped`.
/// A model's errors name them so too.
pub const OWN: &str = "gg:";

/// Where the engine's own Luau is in its checkout. A model's `gg` gives each module but [`KIT`].
const MODULES: &str = "crates/gg-engine/src/luau";

/// Where a checkout of the engine keeps its own drawings' kits.
const KITS: &str = "tools/art/src/kits";

/// The folder of the bodies among them.
const BODIES: &str = "bodies";

/// The module that every body is made with.
const KIT: &str = "kit";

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

    /// The files its Craft stage writes, from the asset root.
    pub fn writes(&self) -> Vec<&String> {
        (self.craft.iter())
            .flat_map(|craft| &craft.writes)
            .collect()
    }
}

/// The modules that the `.model` file at `path` requires by a string, and those they do, each once.
///
/// A path made as the file runs isn't found, so a save of its module leaves a recipe fresh.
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
            let mut module = file.parent().unwrap_or(Path::new("")).to_path_buf();
            for part in spec.trim_end_matches(".luau").split('/') {
                match part {
                    "." | "" => {}
                    ".." => {
                        module.pop();
                    }
                    part => module.push(part),
                }
            }
            module.set_extension("luau");
            if module.is_file() && !found.contains(&module) {
                found.push(module.clone());
                left.push(module);
            }
        }
    }
    found.sort();
    found
}

/// Whether the Luau `text` names `module` of the engine's: `gg.biped`, or `"biped"` to look it up by.
fn uses(text: &str, module: &str) -> bool {
    text.match_indices(module).any(|(at, _)| {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        text[..at].ends_with(['.', '"', '\'']) && !text[at + module.len()..].starts_with(word)
    })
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
    /// The checkout of the engine its cooker is from, whose own Luau is an input of the models that
    /// use it. Without one, a change to it leaves recipes fresh.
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
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == EXTENSION)
            })
            .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
            .filter(|name| check_name(name).is_ok())
            .collect();
        names.sort();
        Ok(names)
    }

    /// The recipe's inputs, with the recipe itself first.
    ///
    /// The rest are its steps and what they use, the models it bakes, the modules those in Luau
    /// require, its look's file if the project has one, and its drawings with the looks and bases
    /// they take. Paths use `/` from the project. The engine's own Luau that its models use is by
    /// name, as `gg:biped`, and its drawings' kits are too, as `gg:tiny.px`.
    pub fn inputs(&self, name: &str, recipe: &Recipe) -> Vec<String> {
        let mut inputs = vec![format!("{FOLDER}/{name}.{EXTENSION}")];
        if let Some(craft) = &recipe.craft {
            inputs.push(format!("{FOLDER}/{}", craft.steps));
            inputs.extend(craft.uses.iter().map(|path| format!("{FOLDER}/{path}")));
        }
        if let Some(bake) = &recipe.bake {
            for model in &bake.models {
                let file = self.model(model);
                inputs.push(self.shown(&file));
                if file.extension().is_some_and(|extension| extension == MODEL) {
                    let modules = required(&file);
                    inputs.extend(modules.iter().map(|module| self.shown(module)));
                    inputs.extend(self.own(modules.iter().chain([&file])));
                }
            }
            let look = self
                .assets
                .join(Look::FOLDER)
                .join(format!("{}.ron", bake.look));
            if look.is_file() {
                inputs.push(self.shown(&look));
            }
        }
        for draw in &recipe.draw {
            inputs.push(format!("{FOLDER}/{}", draw.file));
            // One that doesn't read fails its build, which its own file's next save runs again.
            let uses = Drawing::read(&self.folder().join(&draw.file)).map(|it| it.uses());
            let baked = recipe.bake.as_ref().map(|bake| format!("{}.", bake.sheet));
            let uses = uses.unwrap_or_default();
            let (own, uses): (Vec<_>, Vec<_>) =
                uses.into_iter().partition(|path| path.starts_with(OWN));
            if self.engine.is_some() {
                inputs.extend(own);
            }
            let outside = (uses.into_iter())
                .filter(|path| !baked.as_ref().is_some_and(|baked| path.starts_with(baked)))
                .map(|path| self.asset(&path))
                .filter(|path| path.is_file())
                .map(|path| self.shown(&path));
            inputs.extend(outside);
        }
        // Two stages can read one file, such as the look.
        let mut seen = std::collections::BTreeSet::new();
        inputs.retain(|input| seen.insert(input.clone()));
        inputs
    }

    /// The engine's own modules that `files` of Luau use, by name.
    fn own<'a>(&self, files: impl Iterator<Item = &'a PathBuf>) -> Vec<String> {
        let Some(engine) = &self.engine else {
            return Vec::new();
        };
        let mut texts: Vec<_> = files
            .map(|file| fs::read_to_string(file).unwrap_or_default())
            .collect();
        let named = |folder: &Path, texts: &[String]| -> Vec<String> {
            let entries = fs::read_dir(folder).into_iter().flatten().flatten();
            let mut names: Vec<String> = (entries.map(|entry| entry.path()))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "luau")
                })
                .filter_map(|path| Some(path.file_stem()?.to_str()?.to_owned()))
                .filter(|name| name != KIT && texts.iter().any(|text| uses(text, name)))
                .collect();
            names.sort();
            names
        };
        let modules = engine.join(MODULES);
        let mut found: Vec<String> = Vec::new();
        loop {
            let mut bodies = named(&modules.join(BODIES), &texts);
            if !bodies.is_empty() {
                bodies.push(KIT.to_owned());
            }
            bodies.extend(named(&modules, &texts));
            bodies.retain(|name| !found.contains(name));
            if bodies.is_empty() {
                break;
            }
            // Those use others: `gg.people` a biped.
            let own = bodies.iter().map(|name| self.file(&format!("{OWN}{name}")));
            texts.extend(own.map(|file| fs::read_to_string(file).unwrap_or_default()));
            found.extend(bodies);
        }
        found.iter().map(|name| format!("{OWN}{name}")).collect()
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

    /// Reads a recipe and hashes its inputs for the build's stamp.
    ///
    /// # Errors
    ///
    /// - As [`Recipe::read`] and [`Stamp::hashes`] fail.
    pub fn build_inputs(&self, name: &str) -> Result<(Recipe, BTreeMap<String, String>), Failure> {
        let (recipe, source) = Recipe::read_source(&self.recipe(name)?)?;
        let files = self.inputs(name, &recipe);
        let (file, rest) = files.split_first().expect("the recipe is its first input");
        let mut hashes = Stamp::hashes(self, rest)?;
        // A save after parsing must leave the build stale, even if only a bake option changed.
        hashes.insert(file.clone(), gg_sha256::sha256(source.as_bytes()));
        Ok((recipe, hashes))
    }

    /// `path` from the project's folder, with `/`, or as it is outside it.
    pub fn shown(&self, path: &Path) -> String {
        let inside = path.strip_prefix(&self.project).unwrap_or(path);
        let parts: Vec<_> = inside
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        parts.join("/")
    }

    /// The file of an input or output, as [`inputs`](Self::inputs) names it.
    pub fn file(&self, shown: &str) -> PathBuf {
        let Some(module) = shown.strip_prefix(OWN) else {
            return self.project.join(shown);
        };
        let engine = self.engine.as_deref().unwrap_or(Path::new(""));
        if module.ends_with(&format!(".{}", crate::draw::EXTENSION)) {
            return engine.join(KITS).join(module);
        }
        let modules = engine.join(MODULES);
        let file = format!("{module}.luau");
        match modules.join(BODIES).join(&file) {
            body if body.is_file() => body,
            _ => modules.join(file),
        }
    }
}

/// What a recipe was last built from and wrote: each file's SHA-256 by its path from the
/// project's folder, and by name for the engine's own Luau.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub inputs: BTreeMap<String, String>,
    pub outputs: BTreeMap<String, String>,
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
            hashes.insert(shown.clone(), hash(&place.file(shown))?);
        }
        Ok(hashes)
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
        for (file, hash) in stamp.inputs.iter().chain(&stamp.outputs) {
            if !is_recipe_path(file.strip_prefix(OWN).unwrap_or(file)) {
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
    /// Inputs changed, came or went since it was built. The engine's own Luau is by name, as
    /// `gg:biped`.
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
    let recipe = Recipe::read(&place.recipe(name)?)?;
    let Some(stamp) = Stamp::read(place, name)? else {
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
    let inputs = place.inputs(name, &recipe);
    let mut changed: Vec<String> = (inputs.iter())
        .filter(|input| {
            let now = hash(&place.file(input)).ok();
            now.as_ref() != stamp.inputs.get(*input)
        })
        .cloned()
        .collect();
    changed.extend(
        stamp
            .inputs
            .keys()
            .filter(|input| !inputs.contains(input))
            // Without the engine, what a model uses of it can't be told.
            .filter(|input| place.engine.is_some() || !input.starts_with(OWN))
            .cloned(),
    );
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

    /// A `.model` file bakes from beside its recipe, and an edit to a module that it requires, or
    /// that module does, makes the recipe stale.
    #[test]
    fn a_model_files_modules_are_inputs() {
        let place = place("modules");
        let write = |file: &str, text: &str| {
            let path = place.folder().join(file);
            fs::create_dir_all(path.parent().expect("a folder")).expect("made");
            fs::write(path, text).expect("written");
        };
        write(
            "foes/bat.model",
            "local kit = require('../kit')\nrequire(kit.other)\nreturn kit.bat",
        );
        write(
            "kit.luau",
            "local paint = require \"./shared/paint.luau\"\nreturn {}",
        );
        write("shared/paint.luau", "return {}");
        let recipe = r#"(bake: Some((models: ["foes/bat.model", "models/box.glb"],
            sheet: "textures/bat", look: "side")))"#;
        write("bat.art", recipe);
        let read = Recipe::read(&place.recipe("bat").expect("a path")).expect("a recipe");
        let inputs = place.inputs("bat", &read);
        let expected = [
            "art/bat.art",
            "art/foes/bat.model",
            "art/kit.luau",
            "art/shared/paint.luau",
        ];
        assert_eq!(inputs[..4], expected);
        assert_eq!(inputs[4], place.shown(&place.asset("models/box.glb")));
    }

    /// A change to the engine's own Luau makes stale what uses it, and nothing else.
    #[test]
    fn the_engines_bodies_are_inputs_of_the_models_that_use_them() {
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
        write(art.join("made.luau"), "return gg.biped{}, gg.bipeds");
        write(art.join("sign.model"), "local flat = gg.flat{}");
        write(place.asset("out.png"), "drawn");
        place.engine = Some(engine.clone());
        for name in ["hero", "sign"] {
            let recipe = format!(
                r#"(bake: Some((models: ["{name}.model"], sheet: "{name}", look: "none")))"#
            );
            write(art.join(format!("{name}.art")), &recipe);
            let (_, inputs) = place.build_inputs(name).expect("inputs");
            let outputs = Stamp::hashes(&place, &["out.png".to_owned()]).expect("hashes");
            let stamp = Stamp { inputs, outputs };
            stamp.write(&place, name).expect("written");
        }
        let state = |place: &Place, name| status(place, name).expect("a state");
        let stale = |changed: &[&str]| State::Stale {
            changed: changed.iter().map(ToString::to_string).collect(),
        };
        for (changed, hero, sign) in [
            ("bodies/blob.luau", State::Fresh, State::Fresh),
            ("bodies/biped.luau", stale(&["gg:biped"]), State::Fresh),
            ("flat.luau", stale(&["gg:biped"]), stale(&["gg:flat"])),
            (
                "bodies/kit.luau",
                stale(&["gg:biped", "gg:kit"]),
                stale(&["gg:flat"]),
            ),
        ] {
            write(module(changed), "return 2");
            assert_eq!(state(&place, "hero"), hero, "{changed}");
            assert_eq!(state(&place, "sign"), sign, "{changed}");
        }
        place.engine = None;
        assert_eq!(state(&place, "hero"), State::Fresh, "nothing to tell by");
        let _ = fs::remove_dir_all(&place.project);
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
            ["art/rock.art", "art/rock.json", "models/stump.glb"]
        );
        // An option changes while the bake is running, with the same files on both sides.
        let file = place.recipe("rock").expect("valid");
        fs::write(&file, ROCK.replace("gutter: 2", "gutter: 3")).expect("save");
        fs::write(place.asset("icons/rock.png"), "rock").expect("an output");
        let stamp = Stamp {
            inputs: hashes,
            outputs: Stamp::hashes(&place, &["icons/rock.png".to_owned()]).expect("hashed"),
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
