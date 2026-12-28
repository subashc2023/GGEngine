//! The offline asset cooker: it turns a game's project into the package its builds without `dev`
//! run from.
//!
//! ARCHITECTURE.md's Project state describes it. Files that take more than reading to load are
//! made ahead, as a run would make them. Textures and models are compressed and optimized to load
//! and draw faster. [`cook()`] says what the package holds.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

/// The codes of the cooker's errors and lines.
pub mod codes;
mod texture;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

use gg_api::asset::{self, AssetKind, Found, SOUND_EXTENSIONS, has_extension};
use gg_api::{Fetch, Project};
use gg_engine::cook::{self, Compressed, Kind, Texels, UiAsset, Writer};
use gg_engine::{Error, Result};

/// What [`cook()`] wrote.
#[derive(Debug, PartialEq)]
pub struct Cook {
    /// What the package holds, in path order.
    pub cooked: Vec<Cooked>,
    /// The images it left out because only models name them, by their paths from the asset root,
    /// in path order. Each model holds its images cooked.
    pub left_out: Vec<String>,
    /// What scenes and prefabs name that the fetch list gives and nobody fetched, by path, in path
    /// order. A run can't load it from the package.
    pub unfetched: Vec<String>,
    /// The assets without an ID file whose path nothing names, in path order. No scene, prefab, UI
    /// or script of the package reaches them.
    pub unnamed: Vec<String>,
    /// What may name an asset the package doesn't hold, after the file that writes it, where the
    /// cook can't tell: a path that a script may build from more, or an ID in a component of the
    /// game's own that may be an entity's in a prefab's instance.
    pub unsure: Vec<(String, String)>,
    /// The Luau modules it left out because only `.model` files require them, by their paths from
    /// the asset root, in path order. Each model holds the meshes they helped make.
    pub left_out_modules: Vec<String>,
}

/// A file a package holds, as [`cook()`] cooked it.
#[derive(Debug, PartialEq)]
pub struct Cooked {
    /// Its path from the asset root, `/` between its parts.
    pub path: String,
    pub kind: Kind,
    /// Its asset ID, if it has one.
    pub id: Option<u64>,
    /// Its size as a run reads it, which the package may hold compressed.
    pub bytes: usize,
}

/// What [`cook()`] makes of a file under the asset root, by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Take {
    /// As it is.
    File,
    Texture,
    /// With the files it names.
    Model,
    Font,
    Shader,
    /// As it is, once it reads as a UI.
    Ui,
    /// As it is, once it reads as a theme.
    Theme,
    /// A baked sheet's description, as the cells a run draws by.
    Sheet,
}

impl Take {
    /// What a file at `path` is taken as, by its extension in any case.
    ///
    /// `None` for what no run loads, such as code, docs, Luau `.d.luau` definitions, or a model's
    /// buffers, which its model holds.
    fn of(path: &str) -> Option<Self> {
        let path = Path::new(path);
        let bytes = path.file_name()?.as_encoded_bytes();
        if bytes.len() >= b".d.luau".len()
            && bytes[bytes.len() - b".d.luau".len()..].eq_ignore_ascii_case(b".d.luau")
        {
            return None;
        }
        if let Some(kind) = AssetKind::of(path) {
            return Some(match kind {
                AssetKind::Texture => Self::Texture,
                AssetKind::Model => Self::Model,
                AssetKind::Font => Self::Font,
                AssetKind::Prefab => Self::File,
                AssetKind::Ui => Self::Ui,
            });
        }
        if has_extension(path, SOUND_EXTENSIONS) {
            return Some(Self::File);
        }
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "ron" | "luau" => Self::File,
            "slang" => Self::Shader,
            "theme" => Self::Theme,
            "sheet" => Self::Sheet,
            _ => return None,
        })
    }
}

/// Cooks the project whose `project.ron` is in `dir` into the package at `out`, written whole.
/// Returns what it holds and the images it left out. Cooking the same project again gives the same
/// bytes.
///
/// The package holds the files runs load under the asset root, in the folders gg-api's scan goes
/// through. It leaves out:
///
/// - a mod's folder, holding a `mod.ron`, because mods are the player's;
/// - the manifest;
/// - the icon the manifest names, because the game's build compiles it in;
/// - the fetch list;
/// - an image that only models name, because each model holds its images cooked. A scene, prefab,
///   UI, script or other `.ron` file that names the image keeps it, by its ID or its path from the
///   asset root. So does the manifest's `textures`, for code or mods that load the image. No
///   mod's text keeps it, because mods aren't the package's;
/// - a Luau module that only `.model` files require, because each model holds its meshes cooked,
///   and a run would take the module for a script. It may use what only a model's Luau has, such
///   as `gg.toys`.
///
/// Textures go to one level of BC7, or of BC6H for a Radiance HDR, like a layer's texture. Models
/// are optimized and their images compressed, as `model` says. Fonts go as their files, checked as
/// a run reads them. Shaders are compiled, except a file that doesn't compile alone and that another includes. A
/// baked sheet's description, `.sheet`, goes as the cells a run draws by. The rest go as they are.
/// Each texture, model, font, prefab and UI keeps the ID its ID file holds.
///
/// Each UI is checked with the files it uses and the theme that the manifest names, as a run starts
/// with it, and each theme by itself. Each scene, cell and prefab is read as a run reads it, and
/// what it names is looked for in the package. In a component of the game's own, any string may be a
/// name: one that has an asset's extension or an ID's form counts as one.
///
/// Fails, writing nothing, when reading the manifest fails or adding a texture, model, font, UI,
/// theme or shader fails. Also fails with:
///
/// - `cook.unread` for a folder or file it can't read;
/// - `asset.bad_meta` or `asset.meta_case` for an ID file that doesn't read, as gg-api's scan finds
///   it, `asset.meta_unknown` for one holding settings this cooker doesn't know, and
///   `asset.duplicate_id` for an ID two assets' ID files hold;
/// - `asset.no_texture`, `asset.no_model`, `asset.no_font`, `asset.no_prefab` or `asset.no_sound`
///   for what a scene, prefab, UI, theme or the manifest names and a run from the package wouldn't
///   find there, and `cook.missing` for several, all in its message. What the fetch list gives is
///   told in [`Cook::unfetched`] instead;
/// - the run's own error for a scene or prefab that a run would refuse to read;
/// - `cook.uncompressed` for a texture that doesn't compress;
/// - `asset.bad_sheet` for a sheet's description that doesn't read;
/// - `cook.no_start` if the start scene isn't among what it holds, as in a folder the scan skips,
///   and `cook.no_theme` if the theme the manifest names isn't;
/// - `package.unwritten` if the package can't be written.
pub fn cook(dir: &Path, out: &Path) -> Result<Cook> {
    let project = Project::read(dir).map_err(|failure| {
        let code = match failure.code.as_str() {
            read if read == gg_api::codes::PROJECT_READ => gg_api::codes::PROJECT_READ,
            _ => gg_api::codes::PROJECT_BAD,
        };
        Error::new(code, failure.message)
    })?;
    let root = project.assets_dir(dir);
    let (found, unread) = asset::files(&root);
    if let Some(unread) = unread.first() {
        let message = format!(
            "can't read `{}` under the asset root, {}: {}",
            unread.path,
            root.display(),
            unread.error
        );
        return Err(Error::new(codes::COOK_UNREAD, message));
    }
    let mods: Vec<&str> = (found.iter())
        .filter_map(|found| found.path.strip_suffix("/mod.ron"))
        .collect();
    let in_mod = |path: &str| {
        (mods.iter()).any(|dir| {
            path.strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'))
        })
    };
    let (ids, exact) = ids(&root, in_mod)?;
    let (manifest, fetch) = (dir.join(Project::FILE), dir.join(Fetch::FILE));
    // The icon is the executable's and the window's, which the game's build compiles in.
    let icon = project.icon_path(dir);
    let unpacked = |file: &Path| file == manifest || file == fetch || icon.as_deref() == Some(file);
    let taken: Vec<_> = (found.iter())
        .filter(|found| !in_mod(&found.path) && !unpacked(&found.file))
        .filter_map(|found| Some((found, Take::of(&found.path)?)))
        .collect();
    let mut package = Package {
        writer: Writer::new(
            &project.assets,
            Some(&project.start),
            project.relay.as_deref(),
        )
        .theme(project.theme.as_deref())
        .identifier(project.identifier.as_deref())
        .fallback_fonts(project.fallback_fonts.iter().map(String::as_str)),
        cooked: BTreeMap::new(),
        model_images: BTreeMap::new(),
    };
    // An image only models name is left out before anything is made, so it's never compressed.
    let code: Vec<&Found> = (found.iter().filter(|found| found.path.ends_with(".rs"))).collect();
    let named = Named::new(&root, &ids, &taken, &code);
    let (left_out, taken): (Vec<_>, Vec<_>) = (taken.into_iter()).partition(|(found, take)| {
        let path = &found.path;
        let leaves = is_luau(path) || (*take == Take::Texture && !project.loads_texture(path));
        leaves && named.model_only(path)
    });
    let left_out = (left_out.into_iter()).map(|(found, _)| found.path.clone());
    let (left_out_modules, left_out) = left_out.partition(|path| is_luau(path));
    let checked: Vec<(&Found, Take)> = (taken.iter().copied())
        .filter(|(found, _)| names_assets(&found.path))
        .collect();
    // Files are made on the job system's threads, then added as a cook of one file at a time would
    // add them. Shaders go last, and each kind goes in the scan's order, so the cook fails where
    // that cook would fail first.
    let theme = project.theme.as_deref();
    let made = cook::in_order(taken, &|(found, take)| {
        let exact = exact.contains(&found.path);
        (found, make(found, take, exact, &root, theme))
    });
    let mut shaders = Vec::new();
    let mut uis = Vec::new();
    for (Found { path, file }, made) in made {
        let id = ids.get(path).copied();
        match made {
            Made::Entry(kind, data) => package.add(path, id, kind, data?)?,
            Made::Model(cooked) => {
                let (data, images) = cooked?;
                package.add(path, id, Kind::Model, data)?;
                package.model_images.insert(path.clone(), images);
            }
            Made::Shader(compiled) => shaders.push((path, file, compiled)),
            Made::Ui(read) => {
                let cook::ReadUi { bytes, named } = read?;
                package.add(path, id, Kind::File, bytes)?;
                uis.push((path, named));
            }
        }
    }
    // A file that doesn't compile alone may be a module that others include. slangc lists such a
    // module with the files it read.
    let mut included = BTreeSet::new();
    let mut failed = Vec::new();
    for (path, file, compiled) in shaders {
        match compiled {
            Ok((spirv, read)) => {
                let read = read.iter().skip(1);
                included.extend(read.filter_map(|file| fs::canonicalize(file).ok()));
                package.add(path, None, Kind::Shader, spirv)?;
            }
            Err(error) => failed.push((file, error)),
        }
    }
    if let Some(error) = unincluded_shader_error(
        failed
            .into_iter()
            .map(|(file, error)| (file.as_path(), error)),
        &included,
    ) {
        return Err(error);
    }
    let fetch = if dir.join(Fetch::FILE).exists() {
        Fetch::read(dir).map_err(|failure| Error::new(gg_api::codes::FETCH_BAD, failure.message))?
    } else {
        Fetch(Vec::new())
    };
    let mut finder = Finder {
        root: &root,
        paths: ids.iter().map(|(path, &id)| (id, &**path)).collect(),
        package: &package,
        fetch: &fetch,
        without_id: (found.iter())
            .filter(|found| !in_mod(&found.path) && !ids.contains_key(&found.path))
            .filter_map(|found| Some((AssetKind::of(Path::new(&found.path))?, &*found.path)))
            .collect(),
        unfetched: BTreeSet::new(),
    };
    let mut missing = Vec::new();
    for (ui, named) in uis {
        for (kind, name) in &named {
            missing.extend(finder.find((*kind).into(), name, &format!("UI {ui}")));
        }
    }
    for texture in &project.textures {
        // A folder names every image in it.
        let folder = format!("{texture}/");
        if !package.cooked.keys().any(|path| path.starts_with(&folder)) {
            missing.extend(finder.find(Wanted::Texture, texture, Project::FILE));
        }
    }
    let scenes = cook::Scenes::default();
    let mut unsure = Vec::new();
    let start = project.start_path(dir);
    let entry = within(&root, &start);
    for (Found { path, file }, _) in &checked {
        let first = entry.as_ref() == Some(path);
        if has_extension(file, &["ron"]) {
            gg_engine::ecs::check_scene_save(file)?;
        }
        missing.extend(finder.check_scene(&scenes, path, first, &mut unsure)?);
        finder.check_script(path, file, &mut unsure)?;
    }
    let unfetched = finder.unfetched.into_iter().collect();
    let unnamed = (finder.without_id.iter())
        .filter(|(_, path)| package.cooked.contains_key(*path) && !named.named.contains(*path))
        .map(|&(_, path)| path.to_owned())
        .collect();
    if missing.len() > 1 {
        let each: Vec<_> = missing.iter().map(|error| format!("- {error:#}")).collect();
        let message = format!(
            "{} names lead to nothing that a run finds in the package:\n{}",
            missing.len(),
            each.join("\n")
        );
        return Err(Error::new(codes::COOK_MISSING, message));
    }
    if let Some(error) = missing.pop() {
        return Err(error);
    }
    // The start scene is what every run loads first. The cook can't know other files, which code
    // names.
    if !entry.is_some_and(|start| package.cooked.contains_key(&start)) {
        let message = format!(
            "the start scene, {}, isn't under the asset root, {}, where the cook looks",
            start.display(),
            root.display()
        );
        return Err(Error::new(codes::COOK_NO_START, message));
    }
    if let Some(theme) = theme.filter(|&theme| !package.cooked.contains_key(theme)) {
        let message = format!(
            "the UIs' theme, {theme}, isn't under the asset root, {}, where the cook looks",
            root.display()
        );
        return Err(Error::new(codes::COOK_NO_THEME, message));
    }
    for font in &project.fallback_fonts {
        if !(package.cooked.get(font)).is_some_and(|cooked| cooked.kind == Kind::Font) {
            let message = format!(
                "the fallback font {font} isn't under the asset root, {}, where the cook looks",
                root.display()
            );
            return Err(Error::new(gg_engine::world_codes::ASSET_NO_FONT, message));
        }
    }
    package.writer.write(out)?;
    let cooked = package.cooked.into_values().collect();
    Ok(Cook {
        cooked,
        left_out,
        unfetched,
        unnamed,
        unsure,
        left_out_modules,
    })
}

/// What models and text name, which tells the images and Luau modules only models name.
struct Named {
    /// The files that models read besides their own, by their paths from the asset root.
    modeled: BTreeSet<String>,
    /// The assets that text names and the modules that scripts require, directly or not, by their
    /// paths from the asset root.
    named: BTreeSet<String>,
}

impl Named {
    /// What `taken`'s models and text name, under asset root `root`, where `ids` holds the assets'
    /// IDs by their paths.
    ///
    /// - A model names the image files it reads. Its images aren't decoded here. A `.model` file
    ///   names the modules it requires.
    /// - Text is a scene, prefab, UI, script or other `.ron` file, or `code`. It names an asset by
    ///   a word that is the asset's ID or its path from the root, as scenes, prefabs and UIs name
    ///   textures. A word lies between quotes, whitespace and RON's or Luau's punctuation.
    /// - A model's image named by the model and its index, `<model>#<index>`, names the model,
    ///   which holds the image.
    /// - A script names the modules it requires, and those they require. A `.luau` file is a script
    ///   here unless a model requires it.
    ///
    /// A model or text that can't be read names nothing here. Making it fails later, in the
    /// scan's order.
    fn new(
        root: &Path,
        ids: &HashMap<String, u64>,
        taken: &[(&Found, Take)],
        code: &[&Found],
    ) -> Self {
        let read: Vec<(&Found, Take)> = (taken.iter().copied())
            .filter(|&(found, take)| take == Take::Model || names_assets(&found.path))
            .chain(code.iter().map(|&found| (found, Take::File)))
            .collect();
        let read = cook::in_order(read, &|(Found { path, file }, take)| match take {
            Take::Model => cook::model_files(path, file).ok().map(Read::Model),
            _ => fs::read(file).ok().map(|text| Read::Text(path, text)),
        });
        let paths: HashMap<u64, &str> = ids.iter().map(|(path, &id)| (id, &**path)).collect();
        let mut named = BTreeSet::new();
        let mut modeled = BTreeSet::new();
        let mut requires = BTreeMap::new();
        for read in read.into_iter().flatten() {
            match read {
                // The model's own file comes first.
                Read::Model(files) => {
                    let others = (files.iter().skip(1)).filter_map(|file| from_root(root, file));
                    modeled.extend(others);
                }
                Read::Text(path, text) => {
                    let text = String::from_utf8_lossy(&text);
                    if is_luau(path) {
                        requires.insert(path, cook::required_modules(path, &text));
                    }
                    scan_words(&text, |word| {
                        let path = if cook::is_id(word) {
                            let id = u64::from_str_radix(word, 16).ok();
                            id.and_then(|id| paths.get(&id))
                                .map(|&path| path.to_owned())
                        } else if AssetKind::of(Path::new(word)).is_some() {
                            cook::within(root, word)
                        } else {
                            None
                        };
                        named.extend(path);
                    });
                }
            }
        }
        let mut reached: Vec<&str> = (requires.keys().copied())
            .filter(|&path| !modeled.contains(path))
            .collect();
        while let Some(path) = reached.pop() {
            for module in requires.get(path).into_iter().flatten() {
                if named.insert(module.clone()) {
                    reached.push(module);
                }
            }
        }
        Self { modeled, named }
    }

    /// Whether models name the image or module at `path` from the asset root, and no text does.
    fn model_only(&self, path: &str) -> bool {
        self.modeled.contains(path) && !self.named.contains(path)
    }
}

/// Visits asset-path and ID candidates in `text`: punctuation-delimited tokens and matched quoted
/// spans (preserving spaces inside quotes).
fn scan_words(text: &str, mut visit: impl FnMut(&str)) {
    let apart = |c: char| c.is_whitespace() || "\"'`()[]{},:;=#".contains(c);
    for line in text.lines() {
        for word in line.split(apart) {
            if !word.is_empty() {
                visit(word);
            }
        }
        let bytes = line.as_bytes();
        for quote in *b"\"'`" {
            let mut i = 0;
            while i < bytes.len() {
                let starts_quote = bytes[i] == quote
                    && (quote != b'\'' || i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
                if starts_quote {
                    let start = i + 1;
                    let mut j = start;
                    let mut closed = None;
                    while j < bytes.len() {
                        if bytes[j] == b'\\' {
                            j = (j + 2).min(bytes.len());
                            continue;
                        }
                        let ends_quote = bytes[j] == quote
                            && (quote != b'\''
                                || !bytes[j - 1].is_ascii_alphanumeric()
                                || !bytes.get(j + 1).is_some_and(u8::is_ascii_alphanumeric));
                        if ends_quote {
                            closed = Some(j);
                            break;
                        }
                        j += 1;
                    }
                    if let Some(end) = closed {
                        let span = &line[start..end];
                        if !span.is_empty() {
                            visit(span);
                        }
                        i = end + 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
        }
    }
}

/// Returns the first failed shader that isn't known to be included by another compiled shader.
///
/// A shader whose path fails to canonicalize is treated as unincluded so canonicalize errors never
/// swallow shader compile failures.
fn unincluded_shader_error<'a>(
    failed: impl IntoIterator<Item = (&'a Path, Error)>,
    included: &BTreeSet<PathBuf>,
) -> Option<Error> {
    failed
        .into_iter()
        .find(|(file, _)| !fs::canonicalize(file).is_ok_and(|file| included.contains(&file)))
        .map(|(_, error)| error)
}

/// Whether a file at `path` is text that may name assets: a scene, prefab, UI, theme, script or
/// other `.ron` file.
fn names_assets(path: &str) -> bool {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str());
    let extension = extension.map(str::to_ascii_lowercase);
    matches!(
        extension.as_deref(),
        Some("ron" | "prefab" | "ui" | "theme" | "luau")
    )
}

/// Whether the file at `path` is Luau: a script, or a module that scripts or models require.
fn is_luau(path: &str) -> bool {
    has_extension(Path::new(path), &["luau"])
}

/// `file`'s path from `root`, with `/` between its parts, and `.` and `..` resolved as written.
/// `None` outside the root.
fn from_root(root: &Path, file: &Path) -> Option<String> {
    let parts = file.strip_prefix(root).ok()?.components();
    let parts = parts.map(|part| part.as_os_str().to_str());
    cook::within(root, &parts.collect::<Option<Vec<_>>>()?.join("/"))
}

/// What [`Named::new`] reads of a model or text.
enum Read<'a> {
    /// The files the model reads, its own first.
    Model(Vec<PathBuf>),
    /// The text's path from the asset root, and what it holds.
    Text(&'a str, Vec<u8>),
}

/// What [`cook()`] makes of a file, or why it can't, to add to the package.
enum Made {
    Entry(Kind, Result<Vec<u8>>),
    /// A cooked model's bytes and how many images it holds.
    Model(Result<(Vec<u8>, usize)>),
    Ui(Result<cook::ReadUi>),
    /// Its SPIR-V and the files slangc read, its own first.
    Shader(Result<(Vec<u8>, Vec<PathBuf>)>),
}

/// What [`cook()`] makes of `found`, under asset root `root`, taken as `take`. A texture is kept
/// `exact` if its ID file says so, and a UI is checked with `theme`, the project's.
fn make(found: &Found, take: Take, exact: bool, root: &Path, theme: Option<&str>) -> Made {
    let Found { path, file } = found;
    match take {
        Take::File => Made::Entry(Kind::File, read(file)),
        Take::Texture => {
            let ktx2 = cook::read_image(path, file).and_then(|image| {
                // A Radiance HDR's as BC6H; sprite maps as mipmapped BC5 / Toksvig-widened BC7
                // UNORM; baked `.sheet` colors as mipmapped BC7 sRGB; plain textures as 1-level
                // BC7 sRGB (or uncompressed RGBA8 where kept `exact`).
                if image.format == cook::Format::Rgba16f {
                    return texture::sky(path, image.size, &image.pixels);
                }
                if let Some(map) = cook::sheet_map_kind(file) {
                    if exact {
                        return texture::exact(path, image.size, &image.pixels, true);
                    }
                    let mut pixels = image.pixels;
                    cook::add_map_mipmaps(&mut pixels, image.size);
                    if map == cook::Map::MetallicRoughness
                        && let Some(normal_file) = cook::sheet_normal_beside(file)
                        && normal_file.is_file()
                        && let Ok(normals) = cook::read_image(path, &normal_file)
                        && normals.format == cook::Format::Rgba8
                    {
                        cook::widen_by_normals(
                            &mut pixels,
                            image.size,
                            &normals.pixels,
                            normals.size,
                            1.0,
                        );
                    }
                    let compressed = Compressed::of(Texels::Map(map));
                    return texture::compress(path, image.size, &pixels, true, compressed);
                }
                if exact {
                    return texture::exact(path, image.size, &image.pixels, false);
                }
                let mut pixels = image.pixels;
                let mipmapped = cook::sheet_beside(file).is_file();
                if mipmapped {
                    cook::add_levels(
                        &mut pixels,
                        image.size,
                        Texels::Color(cook::Mipmaps::AlphaWeighted),
                    );
                }
                // As a development run does. A run does it to an `exact` sheet as it loads.
                cook::clear_rims(&mut pixels, image.size);
                texture::compress(path, image.size, &pixels, mipmapped, Compressed::Bc7Srgb)
            });
            Made::Entry(Kind::Texture, ktx2)
        }
        Take::Model => Made::Model(model(path, file)),
        Take::Font => Made::Entry(Kind::Font, cook::read_font(path, file)),
        Take::Shader => Made::Shader(cook::compile_shader(path, file)),
        Take::Ui => Made::Ui(cook::read_ui(path, root, theme)),
        Take::Theme => Made::Ui(cook::read_theme(path, root)),
        Take::Sheet => Made::Entry(Kind::Sheet, sheet(path, file)),
    }
}

/// Sheet `path`'s description at `file`, cooked as the cells a run draws by.
///
/// Fails with `asset.bad_sheet` for a file that doesn't read as a sheet's description.
fn sheet(path: &str, file: &Path) -> Result<Vec<u8>> {
    let sheet = gg_api::Sheet::read(file).map_err(|failure| {
        Error::new(
            gg_engine::world_codes::ASSET_BAD_SHEET,
            format!("sheet `{path}`: {}", failure.message),
        )
    })?;
    let cells = cook::SheetCells::from_checked_parts(
        path,
        [sheet.size, sheet.cell],
        (sheet.gutter, sheet.columns),
        (sheet.tile, sheet.span),
        sheet.pivot,
        &sheet.maps,
    )?;
    let cells = cells.with_names((sheet.directions, sheet.front), sheet.cells());
    let packed = sheet.packed.map(|packed| (packed.size, packed.cells));
    let cells = cells.with_crisp(sheet.crisp).with_packed(path, packed)?;
    Ok(cells.cooked())
}

/// What a name is to lead to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    Texture,
    Model,
    Font,
    Prefab,
    Sound,
    /// An asset of a kind the cook can't tell, by an ID that no asset has.
    Any,
}

impl From<UiAsset> for Wanted {
    fn from(kind: UiAsset) -> Self {
        match kind {
            UiAsset::Font => Self::Font,
            UiAsset::Texture => Self::Texture,
            UiAsset::Sound => Self::Sound,
        }
    }
}

impl Wanted {
    /// The code of its refusal, its word, the kind a package holds it as and its kind of asset.
    fn told(self) -> (gg_diag::Code, &'static str, Kind, Option<AssetKind>) {
        use gg_engine::world_codes as codes;
        match self {
            Self::Texture => (
                codes::ASSET_NO_TEXTURE,
                "texture",
                Kind::Texture,
                Some(AssetKind::Texture),
            ),
            Self::Model => (
                codes::ASSET_NO_MODEL,
                "model",
                Kind::Model,
                Some(AssetKind::Model),
            ),
            Self::Font => (
                codes::ASSET_NO_FONT,
                "font",
                Kind::Font,
                Some(AssetKind::Font),
            ),
            Self::Prefab => (
                codes::ASSET_NO_PREFAB,
                "prefab",
                Kind::File,
                Some(AssetKind::Prefab),
            ),
            Self::Sound => (gg_engine::codes::ASSET_NO_SOUND, "sound", Kind::File, None),
            Self::Any => (
                gg_engine::codes::ASSET_UNKNOWN_ID,
                "asset",
                Kind::File,
                None,
            ),
        }
    }
}

/// Finds in a package what its files name, as a run from it would.
struct Finder<'a> {
    root: &'a Path,
    /// Each asset's path by its ID.
    paths: HashMap<u64, &'a str>,
    package: &'a Package,
    fetch: &'a Fetch,
    /// The assets without an ID file, by path.
    without_id: Vec<(AssetKind, &'a str)>,
    /// See [`Cook::unfetched`].
    unfetched: BTreeSet<String>,
}

impl Finder<'_> {
    /// Why a run from the package wouldn't find the asset that `by` names `name`, or `None` if it
    /// would. What the fetch list gives is noted in `unfetched` and isn't refused.
    ///
    /// The refusal is `asset.no_texture`, `asset.no_model`, `asset.no_font`, `asset.no_prefab` or
    /// `asset.no_sound`, for:
    ///
    /// - an ID no asset has;
    /// - an absolute path or one outside the root;
    /// - a file the package doesn't hold, or holds as another kind;
    /// - an image the model doesn't have.
    fn find(&mut self, wanted: Wanted, name: &str, by: &str) -> Option<Error> {
        let (code, what, ..) = wanted.told();
        let why = self.lost(wanted, name)?;
        let message = format!("{by} names the {what} `{name}`, which a run can't load: {why}");
        Some(Error::new(code, message))
    }

    /// Why a run wouldn't find `name`, for [`find`](Self::find).
    fn lost(&mut self, wanted: Wanted, name: &str) -> Option<String> {
        let (_, what, held, kind) = wanted.told();
        if wanted == Wanted::Model
            && let Some(shape) = cook::shape(name)
        {
            return shape.err().map(|error| format!("{error:#}"));
        }
        let image = name.rsplit_once('#').filter(|&(_, image)| {
            wanted == Wanted::Texture
                && !image.is_empty()
                && image.bytes().all(|b| b.is_ascii_digit())
        });
        let (asset, held, kind) = match image {
            Some((model, _)) => (model, Kind::Model, Some(AssetKind::Model)),
            None => (name, held, kind),
        };
        let fetched = |file: &gg_api::fetch::File<'_>| match file.id {
            Some(id) if cook::is_id(asset) => id.to_string() == asset,
            _ => file.path == asset,
        };
        let path = if cook::is_id(asset) {
            let id = u64::from_str_radix(asset, 16).ok();
            id.and_then(|id| self.paths.get(&id))
                .map(|&path| path.to_owned())
        } else {
            match cook::within(self.root, asset) {
                Some(path) => Some(path),
                None => return Some("a path names a file under the asset root, from it".into()),
            }
        };
        let holds = (path.as_ref()).and_then(|path| self.package.cooked.get(path));
        let Some(holds) = holds else {
            if let Some(file) = self.fetch.files().find(fetched) {
                self.unfetched.insert(file.path);
                return None;
            }
            return Some(match path {
                Some(path) => format!("the package holds no {path}"),
                None => self.no_id(what, kind),
            });
        };
        let path = &holds.path;
        let another = held == Kind::File && AssetKind::of(Path::new(path)) != kind;
        if holds.kind != held || another {
            return Some(format!("{path} isn't a {what} the package holds"));
        }
        if let Some((_, image)) = image {
            let images = self.package.model_images.get(path).copied().unwrap_or(0);
            if !image.parse::<usize>().is_ok_and(|image| image < images) {
                return Some(format!("model {path} has {images} images"));
            }
        }
        None
    }

    /// Why an ID that no asset has leads nowhere, naming the assets of `kind` that may be meant.
    fn no_id(&self, what: &str, kind: Option<AssetKind>) -> String {
        let mut without = (self.without_id.iter())
            .filter(|&&(of, _)| kind.is_none_or(|kind| of == kind))
            .map(|&(_, path)| path);
        let mut why = "no asset's ID file holds that ID".to_owned();
        if let Some(first) = without.next() {
            let count = 1 + without.count();
            let s = if count == 1 { " has" } else { "s have" };
            why += &format!(
                ". {count} {what}{s} no ID file, {first} the first: if it's one of them, bring \
                 back the ID file it was named by, as a commit may have left it out, or `gg run` \
                 the game to write it a new one and name it by that"
            );
        }
        why
    }

    /// The refusals of what the scene or prefab at `path` names and a run wouldn't find.
    ///
    /// Fails like a run's load for one that doesn't read, with its path beginning the message.
    /// The manifest names the first scene even when its text doesn't look like a scene.
    fn check_scene(
        &mut self,
        scenes: &cook::Scenes,
        path: &str,
        first: bool,
        unsure: &mut Vec<(String, String)>,
    ) -> Result<Vec<Error>> {
        let prefab = AssetKind::of(Path::new(path)) == Some(AssetKind::Prefab);
        if !prefab && !has_extension(Path::new(path), &["ron"]) {
            return Ok(Vec::new());
        }
        let bytes = self.package.writer.entry_bytes(path).expect("added");
        if !first && !prefab && !is_scene(&String::from_utf8_lossy(bytes)) {
            return Ok(Vec::new());
        }
        let most = gg_engine::ecs::MOST_SCENE;
        if !prefab && bytes.len() > most {
            let message = format!("{path}: a scene can't hold more than {most} bytes");
            return Err(Error::new(gg_engine::world_codes::SCENE_FILE, message));
        }
        let text = str::from_utf8(bytes).map_err(|error| {
            Error::new(
                gg_engine::world_codes::SCENE_FILE,
                format!("{path}: {error}"),
            )
        })?;
        let mut told = BTreeSet::new();
        let mut refuses = |name: cook::SceneName<'_>| {
            let (wanted, name) = match name {
                cook::SceneName::Asset(cook::Asset::Texture(name)) => (Wanted::Texture, name),
                cook::SceneName::Asset(cook::Asset::Model(name)) => (Wanted::Model, name),
                cook::SceneName::Asset(cook::Asset::Font(name)) => (Wanted::Font, name),
                cook::SceneName::Asset(cook::Asset::Prefab(name)) => (Wanted::Prefab, name),
                cook::SceneName::Text(name) => match self.meant(name)? {
                    Some(wanted) => (wanted, name),
                    None => (Wanted::Any, name),
                },
            };
            let (code, what, ..) = wanted.told();
            let why = self.lost(wanted, name)?;
            let new = told.insert((what, name.to_owned()));
            let message = format!("a run can't load the {what} `{name}`: {why}");
            new.then(|| Error::new(code, message))
        };
        let at = |error: Error| {
            let message = format!("{path}:{error}");
            error.with_message(message)
        };
        let refused = scenes.refused(text, prefab, &mut refuses).map_err(at)?;
        // An ID may be that of an entity in a prefab's instance, which only a run makes.
        let instances = text.contains("PrefabRoot");
        let (may_be, refused): (Vec<_>, Vec<_>) = (refused.into_iter())
            .partition(|error| instances && error.code() == gg_engine::codes::ASSET_UNKNOWN_ID);
        unsure.extend((may_be.iter()).map(|error| (path.to_owned(), error.to_string())));
        Ok(refused.into_iter().map(at).collect())
    }

    /// The kind of asset that `text`, in a component of the game's own, names by its form, or
    /// `Some(None)` for an ID that no asset has. `None` for what doesn't look like a name, or names
    /// an asset of a kind that scenes don't name.
    fn meant(&self, text: &str) -> Option<Option<Wanted>> {
        let kind = if cook::is_id(text) {
            let id = u64::from_str_radix(text, 16).ok()?;
            let Some(path) = self.paths.get(&id) else {
                return Some(None);
            };
            AssetKind::of(Path::new(path))?
        } else {
            AssetKind::of(Path::new(text)).filter(|_| !text.contains(char::is_whitespace))?
        };
        Some(Some(match kind {
            AssetKind::Texture => Wanted::Texture,
            AssetKind::Model => Wanted::Model,
            AssetKind::Font => Wanted::Font,
            AssetKind::Prefab => Wanted::Prefab,
            AssetKind::Ui => return None,
        }))
    }

    /// Adds to `unsure` each path of a file that runs load which the script at `path` writes and
    /// the package holds nothing at ([`Cook::unsure`]). A path starts at a folder of the root.
    fn check_script(
        &self,
        path: &str,
        file: &Path,
        unsure: &mut Vec<(String, String)>,
    ) -> Result<()> {
        if !has_extension(Path::new(path), &["luau"]) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&read(file)?).into_owned();
        let code = text
            .lines()
            .map(|line| line.split("--").next().unwrap_or(""));
        scan_words(&code.collect::<Vec<_>>().join("\n"), |word| {
            let at_folder = (word.split_once('/'))
                .is_some_and(|(folder, _)| !folder.is_empty() && self.root.join(folder).is_dir());
            let whole = !word.contains(|c: char| c.is_whitespace() || "%*{}<>\\".contains(c));
            if at_folder
                && whole
                && Take::of(word).is_some()
                && let Some(named) = cook::within(self.root, word)
                && !self.package.cooked.contains_key(&named)
            {
                let lost = (path.to_owned(), named);
                if !unsure.contains(&lost) {
                    unsure.push(lost);
                }
            }
        });
        Ok(())
    }
}

/// Whether `.ron` text is a scene's: `(entities: ...` after its comments.
fn is_scene(text: &str) -> bool {
    let mut rest = text.trim_start_matches('\u{feff}');
    let mut next = |wanted: &str| {
        loop {
            rest = rest.trim_start();
            let past = if rest.starts_with("//") {
                rest.find('\n')
            } else if rest.starts_with("/*") {
                rest.find("*/").map(|at| at + 2)
            } else {
                break;
            };
            rest = past.map_or("", |past| &rest[past..]);
        }
        let after = rest.strip_prefix(wanted);
        rest = after.unwrap_or(rest);
        after.is_some()
    };
    next("(") && next("entities") && next(":")
}

/// Model `path`'s file at `file`, cooked as a run from the package reads it, and its image count.
///
/// - Each primitive is packed as a run from glTF packs it ([`cook::pack`]), on the job system's
///   threads: its triangles optimized, with levels of detail and meshlets.
/// - Each image is compressed as what it holds says: BC7 of colors or values, or BC5 of a normal
///   map, with the full mip chain a run makes. A DDS image, as MSFT_texture_dds names one, keeps
///   its BC7 blocks and levels.
///
/// Fails as adding the model fails, and with `cook.uncompressed` for an image that doesn't
/// compress.
fn model(path: &str, file: &Path) -> Result<(Vec<u8>, usize)> {
    let mut model = cook::read_model(path, file)?;
    let compress = |(i, image): (usize, &cook::Image)| {
        let texels = cook::texels(&model, i);
        let name = format!("{path}#{i}");
        // A DDS image: reading the model gives it as blocks. BC7's blocks are the same for colors
        // or values, so the texture's use picks the format.
        if let cook::Format::Bc { mipmapped, .. } = image.format {
            let compressed = match texels {
                Texels::Map(_) => Compressed::Bc7Unorm,
                _ => Compressed::Bc7Srgb,
            };
            return texture::keep(&name, image.size, &image.pixels, mipmapped, compressed);
        }
        let levels = cook::levels(&model, i);
        // Other images have their full chain of levels, which `levels` made.
        texture::compress(&name, image.size, &levels, true, Compressed::of(texels))
    };
    let images = cook::in_order(model.images.iter().enumerate().collect(), &compress);
    let images = images.into_iter().collect::<Result<Vec<_>>>()?;
    let packed = cook::in_order(model.primitives.iter_mut().collect(), &|primitive| {
        cook::pack(path, primitive)
    });
    for (primitive, mesh) in model.primitives.iter_mut().zip(packed) {
        primitive.mesh = Some(mesh?);
    }
    let image_count = model.images.len();
    let bytes = cook::model_bytes(path, &model, &images)?;
    Ok((bytes, image_count))
}

/// A package as [`cook()`] makes it, and what it holds so far.
struct Package {
    writer: Writer,
    /// By their paths.
    cooked: BTreeMap<String, Cooked>,
    /// How many images each cooked model holds, by its path.
    model_images: BTreeMap<String, usize>,
}

impl Package {
    /// Adds `data` as the file at `path` from the asset root. Fails as [`Writer::add`] does.
    fn add(&mut self, path: &str, id: Option<u64>, kind: Kind, data: Vec<u8>) -> Result<()> {
        let bytes = data.len();
        self.writer.add(path, id, kind, data)?;
        let path = path.to_owned();
        let cooked = Cooked {
            path: path.clone(),
            kind,
            id,
            bytes,
        };
        self.cooked.insert(path, cooked);
        Ok(())
    }
}

/// Each asset's ID under `root`, by its path from the root, as its ID file holds it, and the
/// assets whose ID files say `exact`.
///
/// Fails with `asset.bad_meta` or `asset.meta_case` for an ID file that doesn't read, and
/// `asset.duplicate_id` for an ID two ID files hold. Fails with `asset.meta_unknown` for one holding
/// settings this cooker doesn't know, such as a newer engine's: the package couldn't honour them.
fn ids(
    root: &Path,
    in_mod: impl Fn(&str) -> bool,
) -> Result<(HashMap<String, u64>, BTreeSet<String>)> {
    let mut ids = HashMap::new();
    let mut exact = BTreeSet::new();
    let mut holders: HashMap<u64, String> = HashMap::new();
    for scanned in asset::scan(root).assets {
        if in_mod(&scanned.path) {
            continue;
        }
        match scanned.meta {
            None => {}
            Some(Ok(meta)) => {
                let id = meta.id.get();
                if let Some(other) = holders.insert(id, scanned.path.clone()) {
                    let message = format!(
                        "`{other}` and `{}` both have the ID {}: a package names an asset by its \
                         ID, so one's ID file must go, for a run to write it a fresh one",
                        scanned.path, meta.id
                    );
                    return Err(Error::new(gg_engine::codes::ASSET_DUPLICATE_ID, message));
                }
                if !meta.unknown.is_empty() {
                    let message = format!(
                        "`{}`'s ID file holds settings this cooker doesn't know, {}, as a newer \
                         engine's or misspelt ones, which a package can't honour: remove or fix \
                         them, or cook with the engine that wrote them",
                        scanned.path,
                        meta.unknown_names()
                    );
                    return Err(Error::new(gg_engine::codes::ASSET_META_UNKNOWN, message));
                }
                if meta.exact {
                    exact.insert(scanned.path.clone());
                }
                ids.insert(scanned.path, id);
            }
            Some(Err(failure)) => {
                let code = match failure.code.as_str() {
                    case if case == gg_api::codes::ASSET_META_CASE => {
                        gg_api::codes::ASSET_META_CASE
                    }
                    _ => gg_api::codes::ASSET_BAD_META,
                };
                let message = format!("`{}`'s ID file: {}", scanned.path, failure.message);
                return Err(Error::new(code, message));
            }
        }
    }
    Ok((ids, exact))
}

/// Fails with `cook.unread` if `file` can't be read.
fn read(file: &Path) -> Result<Vec<u8>> {
    fs::read(file).map_err(|error| {
        let message = format!("can't read {}", file.display());
        Error::new(codes::COOK_UNREAD, message).with_source(error)
    })
}

/// `file`'s path from `root` as written, with `/` between parts.
/// The package names the file by this path, and a run asks for it by this path. `None` outside the
/// root or through `..`.
fn within(root: &Path, file: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for part in file.strip_prefix(root).ok()?.components() {
        match part {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gg_api::asset::{AssetId, Meta};

    use super::*;

    const PROJECT: &str = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                           \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";

    /// A scene without entities.
    const SCENE: &str = "(\n    entities: {},\n)\n";

    /// A UI of a button, and of the stone texture by its ID and by its path.
    const MENU: &str = r#"
button play "Play"
image { source: "5f3c9a1e07b2d846" }
stack { fill: image "textures/./stone.png" slice 0.3 24 }
"#;

    /// A module that a shader includes, which doesn't compile alone.
    const COMMON: &str = "float4 red() { return float4(1.0, 0.0, 0.0, 1.0); }\n";

    const FLAT: &str = r#"#include "common.slang"
struct Vertex { float3 position; };
struct Push {
    float4x4 clip_from_world;
    Vertex* vertices;
    float4x4* transforms;
    uint2* ids;
    float4* params;
};
[[vk::push_constant]] ConstantBuffer<Push> push;
struct Varyings { float4 position : SV_Position; nointerpolation uint2 id; };
[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    float4 world = mul(push.transforms[instance], float4(push.vertices[index].position, 1.0));
    Varyings out;
    out.position = mul(push.clip_from_world, world);
    out.id = push.ids[instance];
    return out;
}
struct Targets { float4 color : SV_Target0; uint2 id : SV_Target1; };
[shader("fragment")]
Targets fragment_main(Varyings input) {
    Targets out;
    out.color = red();
    out.id = input.id;
    return out;
}
"#;

    /// A test's project in the OS's temporary directory, holding `files`.
    /// `files` are paths from the directory and their text. The directory is removed as this drops.
    struct Fixture(PathBuf);

    /// Fixtures made so far in this process. Their count keeps each one's directory its own, even
    /// when two tests running at once give the same name.
    static FIXTURES: AtomicUsize = AtomicUsize::new(0);

    impl Fixture {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let count = FIXTURES.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("gg-cook-{name}-{}-{count}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let fixture = Self(dir);
            for (path, text) in files {
                fixture.write(path, text.as_bytes());
            }
            fixture
        }

        /// Writes `bytes` at `path` from its directory.
        fn write(&self, path: &str, bytes: &[u8]) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }

        fn texture(&self, path: &str, exact: bool) -> cook::Image {
            let found = Found {
                file: self.0.join(path),
                path: path.to_owned(),
            };
            let Made::Entry(Kind::Texture, Ok(ktx2)) =
                make(&found, Take::Texture, exact, &self.0, None)
            else {
                panic!("{path} cooks as a texture");
            };
            cook::decode_ktx2(&ktx2).expect("reads")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A PNG `size` texels across and down, every one `texel`.
    fn png(size: [u32; 2], texel: [u8; 4]) -> Vec<u8> {
        encode_png(size, &texel.repeat(size[0] as usize * size[1] as usize))
    }

    fn encode_png(size: [u32; 2], pixels: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, size[0], size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(pixels).unwrap();
        writer.finish().unwrap();
        file
    }

    /// The cooker's test model `name`.
    fn test_model(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/models")
            .join(name)
    }

    fn id_file(id: &str) -> String {
        Meta::new(id.parse::<AssetId>().unwrap()).text()
    }

    /// A package holds what runs load, with their IDs, and cooking again gives the same bytes.
    ///
    /// - It holds a compressed texture, a cooked model, and a scene, prefab, UI and script as they
    ///   are.
    /// - It holds a compiled shader, but not the module the shader includes.
    /// - It leaves out the manifest, though not its relay and identifier; the icon and its ID file;
    ///   the fetch list; a mod's folder; and code and notes.
    #[test]
    fn a_package_holds_what_runs_load() {
        let stone = id_file("5f3c9a1e07b2d846");
        let lamp = id_file("6a4d0b2f18c9e357");
        let menu = id_file("7b5e1c3a29d0f468");
        let icon = id_file("8c6f2d4b3ae1f579");
        let (relay, identifier) = ("relay.example.com:7800", "com.studio.game");
        let lines = format!(
            "    identifier: Some(\"{identifier}\"),\n    relay: Some(\"{relay}\"),\n    \
             icon: Some(\"art/icon.png\"),\n)\n"
        );
        let project = PROJECT.replace(")\n", &lines);
        let fixture = Fixture::new(
            "holds",
            &[
                ("project.ron", &project),
                ("fetch.ron", "[]\n"),
                ("scenes/main.ron", SCENE),
                ("prefabs/lamp.prefab", SCENE),
                ("prefabs/lamp.prefab.meta", &lamp),
                ("ui/menu.ui", MENU),
                ("ui/menu.ui.meta", &menu),
                ("textures/stone.png.meta", &stone),
                ("art/icon.png.meta", &icon),
                ("shaders/flat.slang", FLAT),
                ("shaders/common.slang", COMMON),
                ("scripts/spin.luau", "-- Résumé abé1.luau\nreturn nil\n"),
                ("gg.d.luau", gg_api::luau::DEFINITIONS),
                ("abé1.d.luau", "declare y: number\n"),
                ("scripts/types.D.LUAU", "declare x: number\n"),
                ("mods/rainbow/mod.ron", "()"),
                ("mods/rainbow/rainbow.luau", "return nil\n"),
                ("src/main.rs", "fn main() {}\n"),
                ("notes.md", "# Notes\n"),
            ],
        );
        fixture.write("textures/stone.png", &png([5, 3], [90, 80, 70, 255]));
        fixture.write("art/icon.png", &png([256, 256], [200, 120, 40, 255]));
        let crate_model = fs::read(test_model("crate.gltf")).unwrap();
        fixture.write("models/crate.gltf", &crate_model);
        let out = fixture.0.join("target/game.ggpk");
        let cooked = cook(&fixture.0, &out)
            .unwrap_or_else(|error| panic!("{error:#}"))
            .cooked;
        let held: Vec<(&str, Kind, Option<u64>)> = (cooked.iter())
            .map(|cooked| (&*cooked.path, cooked.kind, cooked.id))
            .collect();
        let expected = [
            ("models/crate.gltf", Kind::Model, None),
            (
                "prefabs/lamp.prefab",
                Kind::File,
                Some(0x6a4d_0b2f_18c9_e357),
            ),
            ("scenes/main.ron", Kind::File, None),
            ("scripts/spin.luau", Kind::File, None),
            ("shaders/flat.slang", Kind::Shader, None),
            (
                "textures/stone.png",
                Kind::Texture,
                Some(0x5f3c_9a1e_07b2_d846),
            ),
            ("ui/menu.ui", Kind::File, Some(0x7b5e_1c3a_29d0_f468)),
        ];
        assert_eq!(held, expected);
        let first = fs::read(&out).unwrap();
        // In its header's strings, which gg-engine's tests read back.
        for named in [relay, identifier] {
            let mut held = first.windows(named.len());
            assert!(held.any(|bytes| bytes == named.as_bytes()), "{named}");
        }
        cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        assert_eq!(fs::read(&out).unwrap(), first, "the same bytes");
    }

    /// A texture whose ID file says `exact` cooks to RGBA8, read back as it was; others to BC7,
    /// their transparent texels in the colors beside them, as a development run loads them.
    #[test]
    fn a_texture_kept_exact_cooks_as_rgba8() {
        let exact = id_file("5f3c9a1e07b2d846").replace(",\n)", ",\n    exact: true,\n)");
        let files = [
            ("project.ron", PROJECT),
            ("textures/pixels.png.meta", &*exact),
            ("textures/stone.png.meta", &*id_file("6a4d0b2f18c9e357")),
        ];
        let fixture = Fixture::new("exact", &files);
        // Black where it's transparent, as art tools leave it.
        let [texel, clear] = [[90, 80, 70, 255], [0; 4]];
        let texels = [[texel; 2].concat(), [clear; 3].concat()]
            .concat()
            .repeat(3);
        for name in ["pixels", "stone"] {
            fixture.write(
                &format!("textures/{name}.png"),
                &encode_png([5, 3], &texels),
            );
        }
        let (_, kept) = ids(&fixture.0, |_| false).expect("the IDs");
        assert_eq!(kept, BTreeSet::from(["textures/pixels.png".to_owned()]));
        for (name, format) in [
            ("pixels", gg_engine::cook::Format::Rgba8),
            (
                "stone",
                gg_engine::cook::Format::Bc {
                    compressed: Compressed::Bc7Srgb,
                    mipmapped: false,
                },
            ),
        ] {
            let path = format!("textures/{name}.png");
            let image = fixture.texture(&path, kept.contains(&path));
            assert_eq!(image.size, [5, 3], "{path}");
            assert_eq!(image.format, format, "{path}");
            if name == "pixels" {
                assert_eq!(image.pixels, texels);
            } else {
                let stone = texture::tests::decoded(&image.pixels, [5, 3], Compressed::Bc7Srgb);
                for (i, got) in stone.iter().enumerate() {
                    let expected = [90, 80, 70, if i % 5 < 2 { 255 } else { 0 }];
                    let near = got
                        .iter()
                        .zip(expected)
                        .all(|(&got, want)| got.abs_diff(want) <= 3);
                    assert!(near, "texel {i} is {got:?}, not {expected:?}");
                }
            }
        }
    }

    /// A baked sheet's description cooks as the cells a run draws by; one that doesn't read fails.
    #[test]
    fn a_sheets_description_cooks_as_its_cells() {
        let sheet = gg_api::Sheet {
            look: Some("oblique".into()),
            models: vec!["cliff_00".into(), "cliff_01".into()],
            maps: ["color", "normal", "surface"].map(String::from).to_vec(),
            size: [136, 132],
            cell: [64, 128],
            gutter: 2,
            columns: 2,
            directions: 1,
            front: gg_api::Sheet::AS_MADE,
            tile: Some(1.0),
            pixels_per_metre: 64.0,
            y_scale: std::f32::consts::SQRT_2,
            span: 1.0,
            pivot: [0.0, -0.25],
            camera: [0.382_683_4, 0.0, 0.0, 0.923_879_5],
            glow: 0.0,
            relief: None,
            repeats: None,
            crisp: false,
            clips: Vec::new(),
            packed: None,
        };
        let files = [
            ("project.ron", PROJECT),
            ("art/cliffs.sheet", &*sheet.text()),
            ("art/bad.sheet", "("),
        ];
        let fixture = Fixture::new("sheet", &files);
        let found = |path: &str| Found {
            file: fixture.0.join(path),
            path: path.to_owned(),
        };
        let Made::Entry(Kind::Sheet, Ok(cooked)) = make(
            &found("art/cliffs.sheet"),
            Take::Sheet,
            false,
            &fixture.0,
            None,
        ) else {
            panic!("the sheet cooks");
        };
        let expected = cook::SheetCells::from_parts(
            [[136, 132], [64, 128]],
            (2, 2),
            (Some(1.0), 1.0),
            [0.0, -0.25],
            &sheet.maps,
        );
        let still = |model: &str, first| {
            (
                [model.into(), String::new()],
                [first, 1, 2],
                (0.0, false, 0.0),
            )
        };
        let expected =
            expected.with_names((1, -90.0), [still("cliff_00", 0), still("cliff_01", 1)]);
        assert_eq!(cooked, expected.cooked());
        // A trimmed one's boxes go with it.
        let boxes = vec![[0, 60, 40, 30, 2, 1], [0; 6]];
        let trimmed = gg_api::Sheet {
            packed: Some(gg_api::Packed {
                size: [44, 32],
                cells: boxes.clone(),
            }),
            ..sheet
        };
        std::fs::write(fixture.0.join("art/trimmed.sheet"), trimmed.text()).expect("written");
        let cooked = super::sheet("art/trimmed.sheet", &fixture.0.join("art/trimmed.sheet"));
        let expected = expected.with_packed("trimmed", Some(([44, 32], boxes)));
        assert_eq!(cooked.expect("cooks"), expected.expect("good").cooked());
        let Made::Entry(Kind::Sheet, Err(error)) = make(
            &found("art/bad.sheet"),
            Take::Sheet,
            false,
            &fixture.0,
            None,
        ) else {
            panic!("the bad sheet fails");
        };
        assert_eq!(error.code(), gg_engine::world_codes::ASSET_BAD_SHEET);
    }

    /// Baked `.sheet` colors cook as mipmapped BC7 sRGB, `.normal.png` as mipmapped BC5, and
    /// `.surface.png` as mipmapped BC7 UNORM widened by its sibling normal map's spread.
    #[test]
    fn baked_sheet_colors_and_sprite_maps_cook_with_mipmaps_and_toksvig() {
        let sheet = gg_api::Sheet {
            look: Some("ortho".into()),
            models: vec!["tile".into()],
            maps: ["color", "normal", "surface"].map(String::from).to_vec(),
            size: [2, 2],
            cell: [2, 2],
            gutter: 0,
            columns: 1,
            directions: 1,
            front: gg_api::Sheet::AS_MADE,
            tile: Some(1.0),
            pixels_per_metre: 2.0,
            y_scale: 1.0,
            span: 1.0,
            pivot: [0.0, 0.0],
            camera: [0.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            relief: None,
            repeats: None,
            crisp: false,
            clips: Vec::new(),
            packed: None,
        };
        let files = [
            ("project.ron", PROJECT),
            ("textures/tile.sheet", &*sheet.text()),
        ];
        let fixture = Fixture::new("baked-maps", &files);
        let color = png([2, 2], [200, 180, 160, 255]);
        fixture.write("textures/tile.png", &color);
        fixture.write("textures/plain.png", &color);
        let [left, right] = [[191, 128, 255, 255], [64, 128, 255, 255]];
        fixture.write(
            "textures/tile.normal.png",
            &encode_png([2, 2], [left, right, right, left].as_flattened()),
        );
        fixture.write("textures/tile.surface.png", &png([2, 2], [255, 51, 0, 255]));

        for (path, compressed, mipmapped) in [
            ("textures/tile.png", Compressed::Bc7Srgb, true),
            ("textures/plain.png", Compressed::Bc7Srgb, false),
            ("textures/tile.normal.png", Compressed::Bc5, true),
            ("textures/tile.surface.png", Compressed::Bc7Unorm, true),
        ] {
            let image = fixture.texture(path, false);
            assert_eq!(image.size, [2, 2], "{path}");
            assert_eq!(
                image.format,
                cook::Format::Bc {
                    compressed,
                    mipmapped
                },
                "{path}"
            );
            assert_eq!(
                image.pixels.len(),
                if mipmapped { 32 } else { 16 },
                "{path}"
            );
            if compressed == Compressed::Bc7Unorm {
                // Only the averaged normal map widens roughness, from 0.2 to about 0.71.
                for (level, expected) in [51, 181].into_iter().enumerate() {
                    let mut pixels = [[0u8; 4]; 16];
                    let at = level * 16;
                    bcdec_rs::bc7(&image.pixels[at..at + 16], pixels.as_flattened_mut(), 16);
                    let roughness = pixels[0][1];
                    assert!(
                        roughness.abs_diff(expected) <= 3,
                        "mip {level} roughness {roughness}"
                    );
                }
            }
        }
    }

    /// A scene naming a built-in shape cooks as it is.
    /// The package holds no file for the shape, because every run makes the shape itself.
    #[test]
    fn a_scene_naming_a_shape_cooks_without_it() {
        let scene = SCENE.replace(
            "{}",
            "{\n        \"0000000000000100\": (\n            ModelRoot: (\"gg:cube\"),\n        ),\n    }",
        );
        let files = [("project.ron", PROJECT), ("scenes/main.ron", &*scene)];
        let fixture = Fixture::new("shape", &files);
        let out = fixture.0.join("target/game.ggpk");
        let cooked = cook(&fixture.0, &out)
            .unwrap_or_else(|error| panic!("{error:#}"))
            .cooked;
        let held: Vec<&str> = cooked.iter().map(|cooked| &*cooked.path).collect();
        assert_eq!(held, ["scenes/main.ron"]);
    }

    /// An image that only a model names is left out, because the cooked model holds it.
    ///
    /// Text that names the image by its ID or its path keeps it: a scene, prefab, UI or script. So
    /// does the manifest's `textures`, by the file or its folder. A UI naming the model's image by
    /// the model and its index doesn't keep it. Nor does a mod's script, which only `textures`
    /// keeps the image for.
    #[test]
    fn an_image_only_models_name_is_left_out() {
        let image = "models/fox/Texture.png";
        let id = id_file("a9a6512a3982da6c");
        let textures = |textures: &str| PROJECT.replace(")\n", &format!("    {textures}\n)\n"));
        let by_folder = textures("textures: [\"models/fox\"],");
        let by_file = textures("textures: [\"models/fox/Texture.png\"],");
        let sprite = SCENE.replace(
            "{}",
            "{\n        \"0000000000000100\": (\n            Sprite: (texture: \
             Some(\"a9a6512a3982da6c\")),\n        ),\n    }",
        );
        let prefab = SCENE.replace(
            "{}",
            "{ \"0000000000000100\": (Sprite: (texture: Some(\"models/./fox/Texture.png\"))) }",
        );
        // A case's name, the files it adds or replaces, and whether the image is kept.
        type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], bool);
        let hat = "local hat = 'models/fox/Texture.png'\n";
        let cases: [Case; 10] = [
            ("alone", &[], false),
            (
                "by_model",
                &[("ui/hud.ui", "image { source: \"models/fox/Fox.gltf#0\" }")],
                false,
            ),
            ("scene_id", &[("scenes/main.ron", &sprite)], true),
            ("prefab_path", &[("prefabs/fox.prefab", &prefab)], true),
            (
                "ui_path",
                &[("ui/hud.ui", "image { source: models/fox/Texture.png }")],
                true,
            ),
            (
                "script_path",
                &[("scripts/fox.luau", "local fox = 'models/fox/Texture.png'\n")],
                true,
            ),
            ("manifest_folder", &[("project.ron", &by_folder)], true),
            ("manifest_file", &[("project.ron", &by_file)], true),
            (
                "mod_path",
                &[
                    ("mods/hats/mod.ron", "(name: \"hats\")"),
                    ("mods/hats/hat.luau", hat),
                ],
                false,
            ),
            (
                "mod_manifest",
                &[
                    ("mods/hats/mod.ron", "(name: \"hats\")"),
                    ("mods/hats/hat.luau", hat),
                    ("project.ron", &by_file),
                ],
                true,
            ),
        ];
        let gltf = r#"{
  "asset": { "version": "2.0" },
  "scene": 0,
  "scenes": [{ "nodes": [0] }],
  "nodes": [{ "mesh": 0 }],
  "meshes": [{
    "primitives": [{ "attributes": { "POSITION": 0, "TEXCOORD_0": 1 }, "material": 0 }]
  }],
  "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }],
  "textures": [{ "source": 0 }],
  "images": [{ "uri": "Texture.png" }],
  "accessors": [
    {
      "bufferView": 0,
      "componentType": 5126,
      "count": 3,
      "type": "VEC3",
      "min": [0.0, 0.0, 0.0],
      "max": [1.0, 1.0, 0.0]
    },
    {
      "bufferView": 1,
      "componentType": 5126,
      "count": 3,
      "type": "VEC2"
    }
  ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
    { "buffer": 0, "byteOffset": 36, "byteLength": 24 }
  ],
  "buffers": [{ "byteLength": 60, "uri": "Fox.bin" }]
}"#;
        let triangle: Vec<u8> = [
            0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0,
        ]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
        let texture = png([4, 4], [200, 120, 40, 255]);
        for (name, files, kept) in cases {
            let mut files = files.to_vec();
            for (path, text) in [
                ("project.ron", PROJECT),
                ("scenes/main.ron", SCENE),
                ("models/fox/Fox.gltf", gltf),
                ("models/fox/Texture.png.meta", &id),
            ] {
                if !files.iter().any(|(given, _)| *given == path) {
                    files.push((path, text));
                }
            }
            let fixture = Fixture::new(&format!("model_only_{name}"), &files);
            fixture.write("models/fox/Fox.bin", &triangle);
            fixture.write(image, &texture);
            let out = fixture.0.join("target/game.ggpk");
            let cook = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{name}: {error:#}"));
            let held = |path: &str| cook.cooked.iter().any(|cooked| cooked.path == path);
            assert!(held("models/fox/Fox.gltf"), "{name}");
            assert_eq!(held(image), kept, "{name}");
            let left_out: &[&str] = if kept { &[] } else { &[image] };
            assert_eq!(cook.left_out, left_out, "{name}");
        }
    }

    /// A Luau module that only `.model` files require is left out, directly required or not. One a
    /// script requires is kept, with what it requires.
    ///
    /// The player runs each `.luau` file its package holds, and `gg.toys` is nil outside a model.
    #[test]
    fn a_module_only_models_require_is_left_out() {
        let model = "local land = require(\"./land\")\n\
                     local sizes = require(\"../scripts/sizes\")\n\
                     return land.ball(sizes.radius)\n";
        let land = "local color = require(\"./colors\").grass\n\
                    local ramp = gg.toys.ramp\n\
                    return { ball = function(r) return gg.sphere({ 0, 0, r }, r):paint(color) end }\n";
        let fixture = Fixture::new(
            "model_modules",
            &[
                ("project.ron", PROJECT),
                ("scenes/main.ron", SCENE),
                ("models/ball.model", model),
                ("models/land.luau", land),
                ("models/colors.luau", "return { grass = \"#7dbb58\" }\n"),
                (
                    "scripts/spin.luau",
                    "local sizes = require(\"./sizes\")\nreturn sizes\n",
                ),
                (
                    "scripts/sizes.luau",
                    "return { radius = require(\"./units\").metre }\n",
                ),
                ("scripts/units.luau", "return { metre = 1 }\n"),
            ],
        );
        let out = fixture.0.join("target/game.ggpk");
        let cook = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        let held: Vec<&str> = cook.cooked.iter().map(|cooked| &*cooked.path).collect();
        let kept = [
            "models/ball.model",
            "scenes/main.ron",
            "scripts/sizes.luau",
            "scripts/spin.luau",
            "scripts/units.luau",
        ];
        assert_eq!(held, kept);
        let left_out = ["models/colors.luau", "models/land.luau"];
        assert_eq!(cook.left_out_modules, left_out);
        assert!(cook.left_out.is_empty());
    }

    /// A model cooks to what a run reads.
    /// Its primitives each get levels of detail, and the first level is the primitive's own
    /// triangles. Its images are compressed as what they hold, with full mip chains.
    #[test]
    fn a_model_cooks_to_what_a_run_reads() {
        use Compressed::{Bc5, Bc7Srgb, Bc7Unorm};

        // In first-use order. The tiles use color, metallic-roughness and normal maps.
        for (name, formats) in [
            ("crate.gltf", &[Bc7Srgb][..]),
            ("torus.gltf", &[]),
            ("tiles.gltf", &[Bc7Srgb, Bc7Unorm, Bc5]),
            ("fox/Fox.gltf", &[Bc7Srgb]),
        ] {
            let file = test_model(name);
            let read = cook::read_model(name, &file).unwrap_or_else(|error| panic!("{error:#}"));
            let (bytes, image_count) =
                model(name, &file).unwrap_or_else(|error| panic!("{error:#}"));
            assert_eq!(image_count, formats.len(), "{name}");
            assert_eq!(read.images.len(), formats.len(), "{name}");
            let cooked = cook::read_cooked_model(name, &bytes)
                .unwrap_or_else(|error| panic!("{name}: {error:#}"));
            assert!(!read.primitives.is_empty(), "{name}");
            assert_eq!(cooked.primitives.len(), read.primitives.len(), "{name}");
            for (cooked, read) in cooked.primitives.iter().zip(&read.primitives) {
                let mesh = cooked.mesh.as_ref().expect("a cooked mesh");
                let finest = mesh.lods.levels.first().expect("a level");
                assert_eq!(finest.start, 0, "{name}");
                assert_eq!(finest.count as usize, read.indices.len(), "{name}");
                assert_eq!(finest.error, 0.0, "{name}");
                if name == "torus.gltf" {
                    let lods = &mesh.lods.levels;
                    assert!(lods.iter().any(|lod| lod.count < finest.count), "{lods:?}");
                }
                // Cut into meshlets except where it blends or is skinned. A skinned mesh keeps a
                // weight a vertex.
                let levels = mesh.meshlets.levels.len();
                let skinned = !read.joints.is_empty();
                let cut = if read.blends() || skinned {
                    0
                } else {
                    mesh.lods.levels.len()
                };
                assert_eq!(levels, cut, "{name}");
                let weights = if skinned { mesh.vertices.len() } else { 0 };
                assert_eq!(mesh.skin.len(), weights, "{name}");
            }
            assert_eq!(cooked.images.len(), read.images.len(), "{name}");
            for (i, (cooked, image)) in cooked.images.iter().zip(&read.images).enumerate() {
                assert_eq!(cooked.size, image.size, "{name}");
                let format = cook::Format::Bc {
                    compressed: formats[i],
                    mipmapped: true,
                };
                assert_eq!(cooked.format, format, "{name}'s image {i}");
            }
        }
    }

    /// A BC7 DDS file of `size` texels and DXGI format `format`, holding `levels`' blocks.
    /// `format` is 98 for values or 99 for sRGB. The layout is the one Microsoft's guide gives.
    fn dds(format: u32, size: [u32; 2], levels: &[Vec<u8>]) -> Vec<u8> {
        let mut words = [0u32; 31];
        // Its header's size; DDSD_CAPS, HEIGHT, WIDTH, PIXELFORMAT and MIPMAPCOUNT; its size and
        // levels; its pixel format's size, DDPF_FOURCC, and the four characters of a DX10 header.
        words[0] = 124;
        words[1] = 0x2_1007;
        [words[2], words[3]] = [size[1], size[0]];
        words[6] = levels.len() as u32;
        words[18] = 32;
        words[19] = 0x4;
        words[20] = u32::from_le_bytes(*b"DX10");
        // The DX10 header: its DXGI format, a 2D texture, not a cube, one of them.
        let dx10 = [format, 3, 0, 1, 0];
        let words = words
            .iter()
            .chain(&dx10)
            .flat_map(|word| word.to_le_bytes());
        [b"DDS ".to_vec(), words.collect(), levels.concat()].concat()
    }

    /// A KHR_materials_pbrSpecularGlossiness model whose textures are MSFT_texture_dds images keeps
    /// their blocks and levels. Its diffuse and specular-glossiness maps become sRGB BC7, and its
    /// normal map becomes BC7 of values. Each file's own format doesn't change that.
    #[test]
    fn a_models_dds_images_keep_their_blocks() {
        let floats = |floats: &[f32]| floats.iter().flat_map(|f| f.to_le_bytes()).collect();
        let positions: Vec<u8> = floats(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let uvs: Vec<u8> = floats(&[0., 0., 1., 0., 0., 1.]);
        let bin = [positions, uvs, vec![0, 0, 1, 0, 2, 0, 0, 0]].concat();
        // 8 texels a side: levels of 4 blocks, then 1 each for 4, 2 and 1 texels.
        let levels = |byte: u8| [vec![byte; 64], vec![byte + 1; 16], vec![2; 16], vec![3; 16]];
        let gltf = format!(
            r#"{{
    "asset": {{"version": "2.0"}},
    "extensionsUsed": ["KHR_materials_pbrSpecularGlossiness", "MSFT_texture_dds"],
    "scenes": [{{"nodes": [0]}}],
    "nodes": [{{"mesh": 0}}],
    "meshes": [{{"primitives": [{{
        "attributes": {{"POSITION": 0, "TEXCOORD_0": 1}}, "indices": 2, "material": 0
    }}]}}],
    "accessors": [
        {{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}},
        {{"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"}},
        {{"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}}
    ],
    "materials": [{{
        "normalTexture": {{"index": 2}},
        "extensions": {{"KHR_materials_pbrSpecularGlossiness": {{
            "diffuseTexture": {{"index": 0}},
            "specularGlossinessTexture": {{"index": 1}},
            "glossinessFactor": 0.5
        }}}}
    }}],
    "textures": [
        {{"extensions": {{"MSFT_texture_dds": {{"source": 0}}}}}},
        {{"extensions": {{"MSFT_texture_dds": {{"source": 1}}}}}},
        {{"extensions": {{"MSFT_texture_dds": {{"source": 2}}}}}}
    ],
    "images": [{{"uri": "diffuse.dds"}}, {{"uri": "glossy.dds"}}, {{"uri": "normals.dds"}}],
    "buffers": [{{"uri": "square.bin", "byteLength": {}}}],
    "bufferViews": [
        {{"buffer": 0, "byteOffset": 0, "byteLength": 36}},
        {{"buffer": 0, "byteOffset": 36, "byteLength": 24}},
        {{"buffer": 0, "byteOffset": 60, "byteLength": 6}}
    ]
}}"#,
            bin.len()
        );
        let fixture = Fixture::new("dds", &[("square.gltf", &gltf)]);
        fixture.write("square.bin", &bin);
        // Of values, sRGB, and sRGB: the formats sampling them say.
        let files = [
            ("diffuse.dds", 98, 10),
            ("glossy.dds", 99, 20),
            ("normals.dds", 99, 30),
        ];
        for (name, format, byte) in files {
            fixture.write(name, &dds(format, [8, 8], &levels(byte)));
        }
        let file = fixture.0.join("square.gltf");
        let (bytes, image_count) =
            model("square.gltf", &file).unwrap_or_else(|error| panic!("{error:#}"));
        assert_eq!(image_count, 3);
        let cooked = cook::read_cooked_model("square.gltf", &bytes)
            .unwrap_or_else(|error| panic!("{error:#}"));
        let held: Vec<_> = (cooked.images.iter())
            .map(|image| (image.size, image.format, image.pixels.clone()))
            .collect();
        let blocks = |compressed, byte| {
            let format = cook::Format::Bc {
                compressed,
                mipmapped: true,
            };
            ([8, 8], format, levels(byte).concat())
        };
        let expected = [
            blocks(Compressed::Bc7Srgb, 10),
            blocks(Compressed::Bc7Srgb, 20),
            blocks(Compressed::Bc7Unorm, 30),
        ];
        assert_eq!(held, expected);
    }

    /// A project that wouldn't run alike is refused, and no package is written.
    ///
    /// It's refused for clashing or unreadable IDs, settings an ID file holds that the cooker
    /// doesn't know, an asset that doesn't load, a UI a run would refuse, or a start scene outside
    /// the scan.
    #[test]
    fn a_project_that_wouldnt_run_alike_is_refused() {
        let twice = id_file("5f3c9a1e07b2d846");
        let files = [
            ("a.png", ""),
            ("a.png.meta", &twice),
            ("b.png", ""),
            ("b.png.meta", &twice),
        ];
        refused(
            "twice",
            &files,
            gg_engine::codes::ASSET_DUPLICATE_ID.as_str(),
        );
        let files = [("a.png", ""), ("a.png.meta", "(id: \"5f3c")];
        refused("unread", &files, gg_api::codes::ASSET_BAD_META.as_str());
        let newer = "(id: \"5f3c9a1e07b2d846\", mipmaps: false)";
        refused(
            "newer",
            &[("a.png", ""), ("a.png.meta", newer)],
            "asset.meta_unknown",
        );
        refused(
            "uncompiled",
            &[("broken.slang", "not a shader")],
            "renderer.bad_shader",
        );
        refused(
            "undecoded",
            &[("a.png", "not a PNG")],
            gg_engine::codes::ASSET_BAD_TEXTURE.as_str(),
        );
        refused(
            "unread_model",
            &[("a.gltf", "{}")],
            gg_engine::codes::ASSET_BAD_MODEL.as_str(),
        );
        refused("unnamed", &[("menu.ui", "button \"Play\"")], "ui.bad_name");
        refused("old_ui", &[("menu.ui", "(nodes: [])")], "ui.old_format");
        // A UI naming what a run from the package couldn't load: a texture it doesn't hold, one
        // outside the root, a scene for a texture, and a font by an ID no asset has.
        for (name, ui, code) in [
            (
                "no_texture",
                "image { source: \"ui/none.png\" }",
                "asset.no_texture",
            ),
            (
                "outside",
                "image { source: \"../stone.png\" }",
                "asset.no_texture",
            ),
            (
                "not_texture",
                "image { source: \"scenes/main.ron\" }",
                "asset.no_texture",
            ),
            (
                "no_font",
                "text \"A\" { text.font: \"0123456789abcdef\" }",
                "asset.no_font",
            ),
        ] {
            refused(name, &[("menu.ui", ui)], code);
        }
        // A start scene where the scan doesn't look, as in `tests` at the root.
        let project = PROJECT.replace("\"scenes", "\"tests");
        let files = [("project.ron", &*project), ("tests/main.ron", SCENE)];
        refused("nostart", &files, codes::COOK_NO_START.as_str());
    }

    #[test]
    fn the_start_scene_must_parse_even_without_a_scene_prefix() {
        refused(
            "bad-start",
            &[("scenes/main.ron", "()")],
            "reflect.missing_field",
        );
        let oversized = format!("{SCENE}{}", " ".repeat(gg_engine::ecs::MOST_SCENE));
        refused(
            "huge-start",
            &[("scenes/main.ron", &oversized)],
            "scene.file",
        );
        refused(
            "interrupted",
            &[("scenes/main.ron.gg-save", "Restore the original files")],
            "scene.file",
        );
    }

    /// A package holds the fallback fonts that the manifest names, as fonts. One that isn't there
    /// is refused with `asset.no_font`.
    #[test]
    fn a_package_holds_its_project_s_fallback_fonts() {
        let fonts = "    fallback_fonts: [\n        \"fonts/inter.ttf\",\n    ],\n";
        let project = PROJECT.replace(")\n", &format!("{fonts})\n"));
        let files = [("project.ron", &*project), ("scenes/main.ron", SCENE)];
        let fixture = Fixture::new("fallback", &files);
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/gg-engine");
        let inter = fs::read(engine.join("assets/fonts/Inter/Inter-Regular.ttf"));
        fixture.write("fonts/inter.ttf", &inter.expect("the engine's font"));
        let out = fixture.0.join("target/game.ggpk");
        let cooked = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        let font = cooked
            .cooked
            .iter()
            .find(|cooked| cooked.path == "fonts/inter.ttf");
        assert!(font.is_some_and(|font| font.kind == Kind::Font), "a font");
        refused("no_fallback", &files[..1], "asset.no_font");
    }

    /// A package holds the theme that the manifest names, and its UIs may read its tokens. A theme
    /// with a fault is refused, and so is one that isn't there, a UI the theme doesn't go with, and
    /// a font, texture or sound that isn't there, wherever it's named.
    #[test]
    fn a_package_holds_its_project_s_theme() {
        let project = PROJECT.replace(")\n", "    theme: Some(\"ui/night.theme\"),\n)\n");
        let (theme, hud) = (
            "color.warm: #ff0000",
            "text \"HOT\" { text.color: $color.warm }",
        );
        let files = [
            ("project.ron", &*project),
            ("scenes/main.ron", SCENE),
            ("ui/night.theme", theme),
            ("ui/hud.ui", hud),
        ];
        let fixture = Fixture::new("themed", &files);
        let out = fixture.0.join("target/game.ggpk");
        let cooked = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        let held: Vec<&str> = (cooked.cooked.iter()).map(|cooked| &*cooked.path).collect();
        assert_eq!(held, ["scenes/main.ron", "ui/hud.ui", "ui/night.theme"]);
        for (name, theme, code) in [
            ("bad_theme", "color.warm: $color.gone", "ui.no_token"),
            ("other_theme", "color.hot: #ff0000", "ui.no_token"),
            (
                "no_sound",
                "color.warm: #ff0000\nsound.move: ui/gone.sound",
                "asset.no_sound",
            ),
        ] {
            let files = [
                ("project.ron", &*project),
                ("ui/night.theme", theme),
                ("ui/hud.ui", hud),
            ];
            refused(name, &files, code);
        }
        let files = [("project.ron", &*project)];
        refused("no_theme", &files, codes::COOK_NO_THEME.as_str());
        for (name, ui, code) in [
            (
                "no_image",
                "image { source: ui/gone.png }",
                "asset.no_texture",
            ),
            (
                "no_fill",
                "stack { fill: image ui/gone.png slice 0.3 8 }",
                "asset.no_texture",
            ),
            (
                "no_data",
                "data { icon: image ui/gone.png }",
                "asset.no_texture",
            ),
            (
                "no_font",
                "text \"A\" { text.font: ui/gone.ttf }",
                "asset.no_font",
            ),
        ] {
            refused(name, &[("ui/hud.ui", ui)], code);
        }
    }

    /// A model a run refuses is refused as a run refuses it, naming its mesh, and no package is
    /// written. The model is a triangle spanning -f32::MAX to 0, past packed vertices' reach.
    #[test]
    fn a_model_a_run_refuses_is_refused() {
        let floats =
            |floats: &[f32]| -> Vec<u8> { floats.iter().flat_map(|f| f.to_le_bytes()).collect() };
        let bin = floats(&[-f32::MAX, 0., 0., 0., 0., 0., 0., 1., 0.]);
        let gltf = r#"{
    "asset": {"version": "2.0"},
    "scenes": [{"nodes": [0]}],
    "nodes": [{"mesh": 0}],
    "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
    "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
    "buffers": [{"uri": "far.bin", "byteLength": 36}],
    "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}]
}"#;
        let files = [
            ("project.ron", PROJECT),
            ("scenes/main.ron", SCENE),
            ("far.gltf", gltf),
        ];
        let fixture = Fixture::new("far", &files);
        fixture.write("far.bin", &bin);
        let out = fixture.0.join("game.ggpk");
        let error = cook(&fixture.0, &out).expect_err("a model a run refuses");
        assert_eq!(error.code(), gg_engine::codes::ASSET_BAD_MODEL, "{error:#}");
        assert!(
            error.to_string().contains("mesh \"far.gltf 0/0\""),
            "{error:#}"
        );
        assert!(!out.exists());
    }

    /// Checks that fixture `name` of `files` is refused with `code`, and no package is written.
    /// The fixture gets a manifest and start scene unless `files` gives them.
    fn refused(name: &str, files: &[(&str, &str)], code: &str) {
        let mut files = files.to_vec();
        for (path, text) in [("project.ron", PROJECT), ("scenes/main.ron", SCENE)] {
            if !files.iter().any(|(given, _)| *given == path) {
                files.push((path, text));
            }
        }
        let fixture = Fixture::new(name, &files);
        let out = fixture.0.join("game.ggpk");
        let error = cook(&fixture.0, &out).expect_err(name);
        assert_eq!(error.code(), code, "{name}: {error:#}");
        assert!(!out.exists(), "{name}");
    }

    /// Quoted asset paths containing spaces are extracted by `Named` without splitting on spaces.
    #[test]
    fn quoted_paths_with_spaces_are_kept_by_named() {
        let gltf = r#"{
  "asset": { "version": "2.0" },
  "scene": 0,
  "scenes": [{ "nodes": [0] }],
  "nodes": [{ "mesh": 0 }],
  "meshes": [{
    "primitives": [{ "attributes": { "POSITION": 0, "TEXCOORD_0": 1 }, "material": 0 }]
  }],
  "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }],
  "textures": [{ "source": 0 }],
  "images": [{ "uri": "My%20Texture.png" }],
  "accessors": [
    {
      "bufferView": 0,
      "componentType": 5126,
      "count": 3,
      "type": "VEC3",
      "min": [0.0, 0.0, 0.0],
      "max": [1.0, 1.0, 0.0]
    },
    { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2" }
  ],
  "bufferViews": [
    { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
    { "buffer": 0, "byteOffset": 36, "byteLength": 24 }
  ],
  "buffers": [{ "byteLength": 60, "uri": "Fox.bin" }]
}"#;
        let triangle: Vec<u8> = [
            0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0,
        ]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
        let image = "models/my fox/My Texture.png";
        let files = [
            ("models/my fox/Fox.gltf", gltf),
            (
                "ui/hud.ui",
                "image { source: \"models/my fox/My Texture.png\" }",
            ),
            (
                "scripts/fox.luau",
                "-- don't break on apostrophe\nlocal tex = 'models/my fox/My Texture.png'\n",
            ),
        ];
        let fixture = Fixture::new("quoted_spaces", &files);
        fixture.write("models/my fox/Fox.bin", &triangle);
        fixture.write(image, &png([4, 4], [200, 120, 40, 255]));
        let found = |path: &str| Found {
            file: fixture.0.join(path),
            path: path.to_owned(),
        };
        let model_found = found("models/my fox/Fox.gltf");
        let ui_found = found("ui/hud.ui");
        let script_found = found("scripts/fox.luau");

        // Model alone marks the spaced texture as model-only.
        let alone = Named::new(
            &fixture.0,
            &HashMap::new(),
            &[(&model_found, Take::Model)],
            &[],
        );
        assert!(alone.model_only(image));

        // Double-quoted path with spaces in UI keeps it.
        let from_ui = Named::new(
            &fixture.0,
            &HashMap::new(),
            &[(&model_found, Take::Model), (&ui_found, Take::Ui)],
            &[],
        );
        assert!(!from_ui.model_only(image));

        // Single-quoted path with spaces in Luau (after an apostrophe in a comment) keeps it.
        let from_script = Named::new(
            &fixture.0,
            &HashMap::new(),
            &[(&model_found, Take::Model), (&script_found, Take::File)],
            &[],
        );
        assert!(!from_script.model_only(image));
    }

    /// Assets and `.meta` files inside `mods/` are excluded from `ids()` and base cooking.
    #[test]
    fn mod_metas_are_excluded_from_ids_and_base_cook() {
        let base_id = id_file("5f3c9a1e07b2d846");
        let mod_exact = id_file("6a4d0b2f18c9e357").replace(",\n)", ",\n    exact: true,\n)");
        let files = [
            ("project.ron", PROJECT),
            ("scenes/main.ron", SCENE),
            ("textures/stone.png.meta", &*base_id),
            ("mods/hats/mod.ron", "(name: \"hats\")"),
            // Duplicate ID of base texture, invalid meta, and exact flag inside a mod.
            ("mods/hats/dup.png", ""),
            ("mods/hats/dup.png.meta", &*base_id),
            ("mods/hats/broken.png", ""),
            ("mods/hats/broken.png.meta", "(id: \"broken"),
            ("mods/hats/exact.png", ""),
            ("mods/hats/exact.png.meta", &*mod_exact),
        ];
        let fixture = Fixture::new("mod_ids", &files);
        fixture.write("textures/stone.png", &png([4, 4], [100, 120, 140, 255]));
        let (found_ids, exact) =
            ids(&fixture.0, |path| path.starts_with("mods/hats/")).expect("mod metas skipped");
        assert_eq!(found_ids.len(), 1);
        assert!(found_ids.contains_key("textures/stone.png"));
        assert!(exact.is_empty());

        let out = fixture.0.join("target/game.ggpk");
        let cooked = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        assert!(
            cooked
                .cooked
                .iter()
                .all(|entry| !entry.path.starts_with("mods/"))
        );
    }

    /// Canonicalize failure on a failed shader never swallows its compile error.
    #[test]
    fn shader_canonicalize_failure_surfaces_compile_error() {
        let fixture = Fixture::new(
            "shader_canon",
            &[("included.slang", ""), ("other.slang", "")],
        );
        let included_path = fixture.0.join("included.slang");
        let other_path = fixture.0.join("other.slang");
        let missing_path = fixture.0.join("missing.slang");
        let included = BTreeSet::from([fs::canonicalize(&included_path).expect("canonical")]);

        let err = || Error::new(codes::COOK_UNREAD, "compile failed");
        assert!(unincluded_shader_error([(included_path.as_path(), err())], &included).is_none());
        assert!(unincluded_shader_error([(other_path.as_path(), err())], &included).is_some());
        let surfaced = unincluded_shader_error([(missing_path.as_path(), err())], &included)
            .expect("canonicalize failure must not swallow shader error");
        assert_eq!(surfaced.code(), codes::COOK_UNREAD);
    }

    /// [`Finder::find`] validates `<model>#<index>` references using cached model image counts without
    /// re-reading the model file from disk.
    #[test]
    fn ui_model_image_lookup_uses_cached_count_without_reading_disk() {
        let mut package = Package {
            writer: Writer::new(".", None, None),
            cooked: BTreeMap::new(),
            model_images: BTreeMap::new(),
        };
        package.cooked.insert(
            "models/fox/Fox.gltf".to_owned(),
            Cooked {
                path: "models/fox/Fox.gltf".to_owned(),
                kind: Kind::Model,
                id: None,
                bytes: 0,
            },
        );
        package
            .model_images
            .insert("models/fox/Fox.gltf".to_owned(), 2);
        let mut finder = Finder {
            root: Path::new("/nonexistent/gg-cook-cache-test"),
            paths: HashMap::new(),
            package: &package,
            fetch: &Fetch(Vec::new()),
            without_id: Vec::new(),
            unfetched: BTreeSet::new(),
        };
        let mut find = |image| finder.find(Wanted::Texture, image, "UI ui/hud.ui");
        assert!(find("models/fox/Fox.gltf#1").is_none(), "index 1 fits");
        let error = find("models/fox/Fox.gltf#2").expect("index 2 is out of range");
        assert_eq!(error.code(), gg_engine::world_codes::ASSET_NO_TEXTURE);
        assert!(error.to_string().contains("has 2 images"), "{error}");
    }

    /// What scenes, cells, prefabs and the manifest name and a run wouldn't find fails the cook,
    /// all at once, each with its file, line, entity, component and field.
    ///
    /// - A component of the game's own names by any string with an asset's extension or an ID's
    ///   form, except for an entity's ID.
    /// - What the fetch list gives is told, not refused. So are an asset nothing reaches, and a path
    ///   a script writes that leads nowhere.
    #[test]
    fn names_that_lead_nowhere_fail_the_cook_together() {
        let entity = |components: &str| {
            format!(
                "(\n    entities: {{\n        \"00000000000000a1\": ({components}),\n    }},\n)\n"
            )
        };
        let sprite = |texture: &str| format!("Sprite: (texture: Some(\"{texture}\"))");
        let stone = id_file("5f3c9a1e07b2d846");
        let named = entity(&format!(
            "{}, Hero: (art: \"5f3c9a1e07b2d846\", at: \"00000000000000a1\", note: \"no.png here\")",
            sprite("5f3c9a1e07b2d846")
        ));
        let fetch = format!(
            "[(from: \"https://example.com\", into: \"models\", files: {{\"far.glb\": \"{}\"}}, \
             ids: {{\"far.glb\": \"6a4d0b2f18c9e357\"}})]\n",
            "0".repeat(64)
        );
        let fixture = Fixture::new(
            "missing",
            &[
                ("project.ron", PROJECT),
                ("fetch.ron", &fetch),
                ("scenes/main.ron", &named),
                (
                    "scenes/far.ron",
                    &entity("ModelRoot: (\"6a4d0b2f18c9e357\")"),
                ),
                (
                    "scripts/lost.luau",
                    "spawn(\"textures/gone.png\", \"textures/\" .. name)\n",
                ),
                ("textures/stone.png.meta", &stone),
            ],
        );
        for name in ["stone", "loose"] {
            let png = png([1, 1], [90, 80, 70, 255]);
            fixture.write(&format!("textures/{name}.png"), &png);
        }
        let out = fixture.0.join("target/game.ggpk");
        let held = cook(&fixture.0, &out).unwrap_or_else(|error| panic!("{error:#}"));
        assert_eq!(held.unfetched, ["models/far.glb"]);
        assert_eq!(held.unnamed, ["textures/loose.png"]);
        let script = |path: &str| ("scripts/lost.luau".to_owned(), path.to_owned());
        assert_eq!(held.unsure, [script("textures/gone.png")]);

        fs::remove_file(&out).expect("the package");
        fixture.write(
            "scenes/cell/0_0.ron",
            entity(&sprite("7b5e1c3a29d0f468")).as_bytes(),
        );
        let hero = "Hero: (packs: [Some((\"models/hero.glb\", 3))], by: {1: \"00000000000000a2\"})";
        fixture.write("prefabs/hero.prefab", entity(hero).as_bytes());
        let missing = cook(&fixture.0, &out).expect_err("names that lead nowhere");
        assert_eq!(missing.code(), codes::COOK_MISSING);
        let message = missing.to_string();
        for part in [
            "3 names",
            "scenes/cell/0_0.ron:3:",
            "can't load `Sprite.texture` of entity 00000000000000a1",
            "`7b5e1c3a29d0f468`",
            "1 texture has no ID file, textures/loose.png the first",
            "prefabs/hero.prefab:3:",
            "can't load `Hero.packs[0][0]` of",
            "the package holds no models/hero.glb",
            "`00000000000000a2`",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
        assert!(!out.exists(), "nothing is written");

        fs::remove_file(fixture.0.join("prefabs/hero.prefab")).expect("the prefab");
        let missing = cook(&fixture.0, &out).expect_err("a name that leads nowhere");
        assert_eq!(missing.code(), gg_engine::world_codes::ASSET_NO_TEXTURE);
    }

    /// `scan_words` extracts quoted paths around contractions, delimiter-separated paths inside
    /// quotes, and space-containing quoted paths across all quote delimiters.
    #[test]
    fn scan_words_handles_contractions_delimited_and_spaced_quoted_paths() {
        let collect = |text: &str| {
            let mut words = Vec::new();
            scan_words(text, |word| words.push(word.to_owned()));
            words
        };

        // Contractions on the same line never swallow quoted paths (with or without spaces).
        let contractions = collect(
            "/* hero's */ texture: \"models/hero/tex.png\", /* don't */\n\
             /* hero's */ local p = 'models/my hero/tex.png' -- don't\n",
        );
        assert!(
            contractions.iter().any(|w| w == "models/hero/tex.png"),
            "{contractions:?}"
        );
        assert!(
            contractions.iter().any(|w| w == "models/my hero/tex.png"),
            "{contractions:?}"
        );

        // Comma- and equals-delimited paths inside quotes are still visited individually.
        let delimited = collect("list: \"a.png,b.png\", attr: \"path=c.png\"");
        for expected in ["a.png", "b.png", "c.png"] {
            assert!(
                delimited.iter().any(|word| word == expected),
                "missing {expected} in {delimited:?}"
            );
        }

        // Space-containing paths work across double, single, and backtick quotes, including
        // after escaped quotes on the same line.
        let spaced = collect(
            "a = \"say \\\"hi\\\"\" .. \"models/my fox/a b.png\"\n\
             b = 'say \\'hi\\'' .. 'models/my fox/c d.png'\n\
             c = `models/my fox/e f.png`\n",
        );
        for expected in [
            "models/my fox/a b.png",
            "models/my fox/c d.png",
            "models/my fox/e f.png",
        ] {
            assert!(
                spaced.iter().any(|word| word == expected),
                "missing {expected} in {spaced:?}"
            );
        }
    }

    #[test]
    fn take_of_classifies_all_asset_extensions_case_insensitively() {
        for (path, expected) in [
            ("sounds/hit.wav", Some(Take::File)),
            ("sounds/HIT.OGG", Some(Take::File)),
            ("sounds/loop.flac", Some(Take::File)),
            ("sounds/fx.MP3", Some(Take::File)),
            ("sounds/beep.SOUND", Some(Take::File)),
            ("scenes/main.ron", Some(Take::File)),
            ("prefabs/tree.PREFAB", Some(Take::File)),
            ("scripts/hero.luau", Some(Take::File)),
            ("scripts/hero.LUAU", Some(Take::File)),
            ("textures/stone.png", Some(Take::Texture)),
            ("textures/sky.JPG", Some(Take::Texture)),
            ("textures/sky.jpeg", Some(Take::Texture)),
            ("textures/env.HDR", Some(Take::Texture)),
            ("models/hero.gltf", Some(Take::Model)),
            ("models/hero.GLB", Some(Take::Model)),
            ("fonts/inter.ttf", Some(Take::Font)),
            ("fonts/inter.OTF", Some(Take::Font)),
            ("shaders/flat.SLANG", Some(Take::Shader)),
            ("ui/hud.UI", Some(Take::Ui)),
            ("ui/night.THEME", Some(Take::Theme)),
            ("sprites/hero.SHEET", Some(Take::Sheet)),
            ("scripts/gg.d.luau", None),
            ("scripts/gg.D.LUAU", None),
            ("models/hero.bin", None),
            ("README.md", None),
            ("no_extension", None),
        ] {
            assert_eq!(Take::of(path), expected, "{path}");
        }
    }
}
