//! The loader decodes the images of the textures layers add, models' too, and makes their mip
//! levels.
//!
//! It decodes several at once on `gg-load` threads, off the main thread. An add hands out the
//! texture's handle once the image's header has read, because the header gives its size. The
//! texture shows its stand-in until its pixels have come and frames have streamed them to the GPU.
//! A test's or a replay's context draws nothing: there, each image decodes on the calling thread
//! as it's added.
//!
//! Either way, an image whose header read but whose pixels don't decode warns and keeps its
//! texture's stand-in. The add succeeded, so a replay's adds go like its run's did. An image that
//! decodes logs `asset.texture_decoded` with its time at the debug level, from its thread.

#[cfg(feature = "dev")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use gg_core::{Error, Result};
use gg_renderer::{
    Map, Mipmaps, SkySunData, Texels, Texture, Textures, add_levels, clear_rims, find_sky_sun,
    normal_spread, widen_by_normals,
};
use tracing::debug;

use crate::codes;
use crate::image::{self, Compressed, Format, Image};
use crate::perf;

/// The most threads that decode images.
///
/// Each thread holds its image whole, with its levels and the floats they're made from: some
/// 150 MiB for 4,096 pixels square. A scene's large images all come at once, so the threads could
/// hold over a GiB.
const MOST_THREADS: usize = 8;

/// Decodes textures' images in the order added and fills each texture as its image is done.
///
/// It decodes as many at a time as it has threads. See the module.
pub(crate) struct Loader {
    kind: Kind,
    images: Images,
}

#[derive(Default)]
struct Images {
    /// The textures whose images it's decoding, by index. They take their pixels as they come.
    ///
    /// A forgotten texture takes none: one removed, or given another image meanwhile. Handles are
    /// never reused, so an index names one texture for good.
    pending: HashSet<u32>,
    /// By texture handle, so renames keep the digest and an old decode can't mark a replacement.
    #[cfg(feature = "dev")]
    accepted: HashMap<u32, String>,
}

enum Kind {
    /// Decodes each image on the calling thread as its texture is added, after its handle.
    ///
    /// It leaves the image's levels to the streaming frames, unless rims are cleared in each. It
    /// serves a bake, a test's or a replay's context, and a run whose threads couldn't start.
    Inline {
        /// Whether frames draw its textures. Else no rim shows, so none is cleared.
        drawn: bool,
    },
    /// Decodes on `count` threads, started by the first image (`None` until then).
    Threads {
        count: usize,
        workers: Option<Workers>,
    },
}

/// The threads, from the main thread's side.
///
/// Dropping it lets the threads go unjoined. Each thread ends once its current decode is done,
/// because it finds no one to send to. Meanwhile it holds no file or GPU object, so a run's end
/// doesn't wait for a long decode.
struct Workers {
    jobs: Sender<Job>,
    done: Receiver<Done>,
    /// Each thread, until joined because it panicked.
    threads: Vec<JoinHandle<()>>,
}

/// What an image's pixels become once decoded ([`Loader::load_paired`]).
pub(crate) struct Making {
    /// [`Texels::Color`] or [`Texels::Map`], as RGBA8 holds them.
    pub(crate) texels: Texels,
    /// Whether transparent texels take the colors of the edges beside them ([`clear_rims`]): only
    /// for colors that show by their alpha alone.
    pub(crate) rimless: bool,
    pub(crate) normals: Normals,
}

/// What an image has to do with its material's normal map ([`Making`]).
pub(crate) enum Normals {
    /// Nothing that its texture shows.
    None,
    /// It's a metallic-roughness map, whose levels widen by this normal map's spread at this normal
    /// scale. The normal map is read as far as its header.
    Widen(Image, f32),
    /// It's the normal map, whose spread at each scale fills a texture reserved for it
    /// ([`normal_spread`]).
    Spread(Vec<(Texture, f32)>),
}

/// An image to decode: `texture`'s, `name`'s from `path`, read as far as its header.
///
/// If given, `levels` says which mip levels to make ([`add_levels`]). The texture was reserved for
/// them.
struct Job {
    texture: Texture,
    name: String,
    path: PathBuf,
    image: Image,
    levels: Option<Texels>,
    rimless: bool,
    normals: Normals,
}

/// `texture`'s pixels (levels included) and optional sky sun decoded, or why they didn't.
struct Done {
    texture: Texture,
    name: String,
    path: PathBuf,
    pixels: Result<Vec<u8>>,
    /// The textures of [`Normals::Spread`], each with its levels if the image decoded.
    spreads: Vec<(Texture, Option<Vec<u8>>)>,
    sun: Option<SkySunData>,
    #[cfg(feature = "dev")]
    sha256: Option<String>,
}

impl Loader {
    /// A loader that decodes each image on the calling thread.
    pub(crate) fn inline() -> Self {
        Self {
            kind: Kind::Inline { drawn: true },
            images: Images::default(),
        }
    }

    /// Like [`inline`](Self::inline), for textures that nothing draws.
    pub(crate) fn undrawn() -> Self {
        Self {
            kind: Kind::Inline { drawn: false },
            images: Images::default(),
        }
    }

    /// A loader with threads the first image starts.
    ///
    /// It has half the hardware's threads, at least one and at most [`MOST_THREADS`]. The rest are
    /// for the main, render and game threads. If its threads can't start, decoding falls to the
    /// main thread, warning `engine.loader`.
    pub(crate) fn threaded() -> Self {
        let count = thread::available_parallelism().map_or(1, |count| count.get() / 2);
        Self::on_threads(count.clamp(1, MOST_THREADS))
    }

    /// A loader with `count` threads, started by the first image.
    fn on_threads(count: usize) -> Self {
        Self {
            kind: Kind::Threads {
                count,
                workers: None,
            },
            images: Images::default(),
        }
    }

    /// Like [`load_paired`](Self::load_paired), without a normal map, its colors as they are.
    #[cfg(test)]
    pub(crate) fn load(
        &mut self,
        textures: &mut Textures,
        name: &str,
        path: &Path,
        image: Image,
        texels: impl Into<Texels>,
    ) -> Result<Texture> {
        let making = Making {
            texels: texels.into(),
            rimless: false,
            normals: Normals::None,
        };
        self.load_paired(textures, name, path, image, making)
    }

    /// Hands out a texture of `textures` for `image` and decodes its pixels.
    ///
    /// `image` is `name`'s from `path`, read as far as its header by [`image::load_image`]. Its
    /// pixels decode like [`image::decode_texture`] does, and become what `making` says, with mip
    /// levels per [`Image::texels`].
    ///
    /// - On a thread: the texture shows its stand-in until [`take`](Self::take) fills it. Levels
    ///   are made on the thread too.
    /// - Inline: the texture is filled at once. Levels are left to the streaming frames, unless rims
    ///   are cleared in each.
    ///
    /// Pixels that don't decode warn `asset.bad_texture`, when taken or at once. The texture
    /// keeps its stand-in and the handle stays its own.
    ///
    /// On a thread, the levels' roughness widens by the normals' spread ([`widen_by_normals`]), or
    /// the spread fills its textures, as `normals` says. Inline, neither is done: frames make the
    /// levels plainly, and the spread's textures keep their stand-ins, which spread none.
    ///
    /// Fails like [`Textures::reserve`] does.
    pub(crate) fn load_paired(
        &mut self,
        textures: &mut Textures,
        name: &str,
        path: &Path,
        image: Image,
        making: Making,
    ) -> Result<Texture> {
        let Making {
            texels,
            rimless,
            normals,
        } = making;
        if let Kind::Threads {
            count,
            workers: None,
        } = self.kind
        {
            self.kind = match Workers::start(count) {
                Ok(workers) => Kind::Threads {
                    count,
                    workers: Some(workers),
                },
                Err(error) => {
                    gg_core::log_warn!(
                        error,
                        "{error:#}; images decode on the main thread as they're added"
                    );
                    Kind::Inline { drawn: true }
                }
            };
        }
        // On a thread, colors and maps get their levels with their pixels. Cooked ones bring their
        // own. Inline, the streaming frames make them, because no frame waits for these threads.
        // But frames clear no rims.
        let threaded = matches!(self.kind, Kind::Threads { .. });
        let rimless = rimless && !matches!(self.kind, Kind::Inline { drawn: false });
        let texels = image.texels(texels);
        let (reserved, levels) = if threaded || rimless {
            (texels.with_levels(), Some(texels))
        } else {
            (texels, None)
        };
        let texture = textures.reserve(name, image.size, reserved)?;
        let job = Job {
            texture,
            name: name.to_owned(),
            path: path.to_owned(),
            image,
            levels,
            rimless,
            normals: if threaded { normals } else { Normals::None },
        };
        match &self.kind {
            Kind::Threads {
                workers: Some(workers),
                ..
            } => {
                self.images.pending.insert(texture.index());
                if let Normals::Spread(spreads) = &job.normals {
                    let spreads = spreads.iter().map(|(texture, _)| texture.index());
                    self.images.pending.extend(spreads);
                }
                // Fails only once every thread has panicked. `take` resumes their panics.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "fails only after every thread panicked, and `take` resumes the panic"
                )]
                let _ = workers.jobs.send(job);
            }
            Kind::Inline { .. } => self.images.fill(textures, decode(job)),
            Kind::Threads { workers: None, .. } => unreachable!("started above, or inline"),
        }
        Ok(texture)
    }

    /// Fills each texture whose image the threads have decoded since the last call.
    ///
    /// It warns `asset.bad_texture` of each image that didn't decode, and that texture keeps its
    /// stand-in. It is called as a frame is handed off. A call that finds none allocates nothing.
    ///
    /// # Panics
    ///
    /// - If a thread panicked: the panic is resumed.
    pub(crate) fn take(&mut self, textures: &mut Textures) {
        let Self { kind, images } = self;
        let Kind::Threads {
            workers: Some(workers),
            ..
        } = kind
        else {
            return;
        };
        while let Ok(mut done) = workers.done.try_recv() {
            for (texture, levels) in done.spreads.drain(..) {
                if images.pending.remove(&texture.index())
                    && let Some(levels) = levels
                {
                    let filled = textures.fill(texture, levels);
                    filled.expect("a spread's levels fill the texture reserved for them");
                }
            }
            if images.pending.remove(&done.texture.index()) {
                images.fill(textures, done);
            }
        }
        // A thread ends while the loader holds it only by panicking.
        if let Some(at) = workers.threads.iter().position(JoinHandle::is_finished) {
            match workers.threads.swap_remove(at).join() {
                Err(panic) => panic::resume_unwind(panic),
                Ok(()) => unreachable!("the threads run until the loader lets go"),
            }
        }
    }

    /// Makes `texture` take nothing of its decoding image, because it was removed or given another
    /// image.
    pub(crate) fn forget(&mut self, texture: Texture) {
        self.images.pending.remove(&texture.index());
        #[cfg(feature = "dev")]
        self.images.accepted.remove(&texture.index());
    }

    #[cfg(feature = "dev")]
    pub(crate) fn replaced(&mut self, texture: Texture, sha256: Option<String>) {
        self.forget(texture);
        if let Some(digest) = sha256 {
            self.images.accepted.insert(texture.index(), digest);
        }
    }

    #[cfg(feature = "dev")]
    pub(crate) fn loaded_sha256(&self, texture: Texture) -> Option<&str> {
        self.images
            .accepted
            .get(&texture.index())
            .map(String::as_str)
    }

    /// How many images it's decoding.
    pub(crate) fn pending(&self) -> u32 {
        self.images.pending.len() as u32
    }
}

impl Workers {
    /// Starts `count` threads that decode jobs and send them back until the loader lets go.
    ///
    /// Fails with `engine.loader` if one can't start.
    fn start(count: usize) -> Result<Self> {
        let (jobs, to_decode) = mpsc::channel::<Job>();
        let to_decode = Arc::new(Mutex::new(to_decode));
        let (back, done) = mpsc::channel();
        let threads = (0..count)
            .map(|_| {
                let (to_decode, back) = (Arc::clone(&to_decode), back.clone());
                thread::Builder::new()
                    // Within the 15 bytes Linux keeps of a thread's name.
                    .name("gg-load".to_owned())
                    .spawn(move || {
                        loop {
                            // The lock is held only while waiting for a job, so the others decode
                            // meanwhile.
                            let queue = to_decode.lock().unwrap_or_else(PoisonError::into_inner);
                            let Ok(job) = queue.recv() else {
                                return;
                            };
                            drop(queue);
                            if back.send(decode(job)).is_err() {
                                return;
                            }
                        }
                    })
            })
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|error| {
                let message = "can't start the threads that decode images";
                Error::new(codes::ENGINE_LOADER, message).with_source(error)
            })?;
        Ok(Self {
            jobs,
            done,
            threads,
        })
    }
}

/// Hash the very bytes being decoded, before the decoder consumes them. Model images share the
/// model's path and have no file of their own in the asset list.
#[cfg(feature = "dev")]
pub(crate) fn source_sha256(path: &Path, image: &Image) -> Option<String> {
    use gg_api::asset::{self, AssetKind};

    (matches!(image.format, Format::Png | Format::Jpeg)
        && AssetKind::of(path) == Some(AssetKind::Texture))
    .then(|| asset::sha256(&image.pixels))
}

/// Decodes `job`'s image and makes the mip levels its texture was reserved for.
///
/// Levels are made for PNG or JPEG; cooked images bring their own. A normal map's spread goes where
/// `job` says ([`Normals`]). Logs `asset.texture_decoded` with how long the decode took, and how much
/// of that the levels took, if made.
fn decode(job: Job) -> Done {
    let _zone = gg_core::zone!("decode an image");
    let started = Instant::now();
    let Job {
        texture,
        name,
        path,
        image,
        levels,
        rimless,
        normals,
    } = job;
    let size = image.size;
    #[cfg(feature = "dev")]
    let sha256 = source_sha256(&path, &image);
    let mapped = image.texels(Texels::Map(Map::Normal));
    let (normals, spreads) = match normals {
        Normals::None => (None, Vec::new()),
        Normals::Widen(image, scale) => (Some((image, scale)), Vec::new()),
        Normals::Spread(spreads) => (None, spreads),
    };
    let mut leveled = None;
    // The cooker found a cooked sky's before it compressed the texels.
    let cooked_sun = match image.format {
        Format::Ktx2 {
            compressed: Compressed::Bc6h,
            ..
        } => image::sky_sun(&image.pixels),
        _ => None,
    };
    let mut sun = None;
    let pixels = image::decode_texture(&name, &path, image).map(|image| {
        let mut pixels = image.pixels;
        if let Some(texels) = levels
            && image.format == Format::Rgba8
        {
            let leveling = Instant::now();
            add_paired_levels(&mut pixels, image.size, texels, normals);
            leveled = Some(leveling.elapsed());
        }
        if rimless && image.format == Format::Rgba8 {
            clear_rims(&mut pixels, image.size);
        }
        let sun_texels = match image.format {
            Format::Rgba16f => Some(Texels::Hdr),
            Format::Bc {
                compressed: Compressed::Bc6h,
                ..
            } => Some(Texels::Bc6h),
            _ => None,
        };
        if let Some(texels) = sun_texels {
            sun = cooked_sun.unwrap_or_else(|| find_sky_sun(image.size, &pixels, texels));
        }
        pixels
    });
    let spreads = (spreads.into_iter())
        .map(|(texture, scale)| {
            let levels = pixels.as_ref().ok();
            (
                texture,
                levels.map(|pixels| normal_spread(size, pixels, mapped, scale)),
            )
        })
        .collect();
    if pixels.is_ok() {
        debug!(
            code = codes::ASSET_TEXTURE_DECODED.as_str(),
            texture = &*name,
            path = %path.display(),
            ?size,
            ms = perf::millis(started.elapsed()),
            levels_ms = leveled.map(perf::millis),
            "Texture decoded"
        );
    }
    Done {
        texture,
        name,
        path,
        pixels,
        spreads,
        sun,
        #[cfg(feature = "dev")]
        sha256,
    }
}

/// Whether `image`, a texture of `texels` from the file at `path`, is made
/// [`rimless`](Making::rimless).
///
/// Colors are, unless the file's ID file says `exact`, as that of data drawn as colors does. A
/// sheet's are even then, as `exact` pixel art's: its cells are sprites. In a game's package, what
/// is `exact` is RGBA8, and the cooker cleared the rest.
pub(crate) fn rimless(path: &Path, image: &Image, texels: Texels) -> bool {
    #[cfg(feature = "dev")]
    let marked = || {
        let id_file = gg_api::asset::Meta::path(path);
        gg_api::asset::Meta::read(&id_file).is_ok_and(|meta| meta.exact)
    };
    #[cfg(not(feature = "dev"))]
    let marked = || {
        // A package holds no ID files.
        let _ = path;
        false
    };
    match texels {
        Texels::Color(Mipmaps::None) => {
            !matches!(image.format, Format::Ktx2Rgba8 { .. }) && !marked()
        }
        Texels::Color(_) => true,
        _ => false,
    }
}

/// Adds the mip levels `texels` say to RGBA8 `pixels` of `size`, for a load and a reload alike.
///
/// A metallic-roughness map's levels widen by the spread of its material's `normals`, read as far
/// as their header, at their scale. A normal map that doesn't decode warns from its own texture's
/// load. Where the sizes don't pair, the levels stay plain.
pub(crate) fn add_paired_levels(
    pixels: &mut Vec<u8>,
    size: [u32; 2],
    texels: Texels,
    normals: Option<(Image, f32)>,
) {
    add_levels(pixels, size, texels);
    if let Some((normals, scale)) = normals
        && let Ok(normals) = normals.decoded()
        && normals.format == Format::Rgba8
    {
        widen_by_normals(pixels, size, &normals.pixels, normals.size, scale);
    }
}

impl Images {
    /// Fills `done`'s texture with its pixels, or warns with the decode's error. On an error, the
    /// texture keeps its stand-in.
    fn fill(&mut self, textures: &mut Textures, done: Done) {
        let Done {
            texture,
            name,
            path,
            pixels,
            spreads: _,
            sun,
            #[cfg(feature = "dev")]
            sha256,
        } = done;
        if let Err(error) = pixels.and_then(|pixels| textures.fill_with_sun(texture, pixels, sun)) {
            gg_core::log_warn!(
                error,
                texture = &*name,
                path = %path.display(),
                "{error:#}; it samples as its stand-in, a pixel of white, until its file decodes, as a \
                 development run reloads it"
            );
        } else {
            #[cfg(feature = "dev")]
            if let Some(digest) = sha256 {
                self.accepted.insert(texture.index(), digest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;
    use std::time::Duration;

    use super::*;

    /// A one-row PNG of `width` pixels, its last `cut` bytes cut off, read as far as its header.
    fn read(width: u32, cut: usize) -> Image {
        let pixels = vec![9; width as usize * 4];
        let rgba = (png::ColorType::Rgba, png::BitDepth::Eight);
        let mut file = image::tests::png(rgba.0, rgba.1, width, &pixels, None);
        file.truncate(file.len() - cut);
        image::read(file).expect("its header")
    }

    /// Takes what `loader` decodes, as frames do, until it has nothing pending.
    fn settle(loader: &mut Loader, textures: &mut Textures) {
        let until = Instant::now() + Duration::from_secs(30);
        while loader.pending() > 0 {
            assert!(Instant::now() < until, "the images decode");
            thread::sleep(Duration::from_millis(1));
            loader.take(textures);
        }
    }

    /// Whether `texture` has its pixels.
    ///
    /// Filling a filled texture again is a bug, so it panics. A texture that is still only reserved
    /// refuses pixels of no bytes instead, because no texture has pixels of no bytes.
    fn filled(textures: &mut Textures, texture: Texture) -> bool {
        let fill = AssertUnwindSafe(|| {
            let _ = textures.fill(texture, &[0u8; 0][..]);
        });
        panic::catch_unwind(fill).is_err()
    }

    /// Handles come at once, before the images decode on one or several threads.
    ///
    /// The images are filled as taken: colors, a model's image with its levels, or a map. Inline,
    /// each fills as added.
    #[test]
    fn textures_decode_off_the_main_thread_and_fill_as_taken() {
        let mut textures = Textures::default();
        let path = Path::new("assets/a.png");
        for mut loader in [Loader::on_threads(1), Loader::on_threads(3)] {
            let mut loaded = Vec::new();
            for (width, texels) in [
                (1, Texels::Color(Mipmaps::None)),
                (2, Texels::Color(Mipmaps::None)),
                (3, Texels::Color(Mipmaps::Averaged)),
                (3, Texels::Map(gg_renderer::Map::Normal)),
            ] {
                let texture = loader.load(&mut textures, "a", path, read(width, 0), texels);
                loaded.push(texture.expect("a handle"));
            }
            assert_eq!(loader.pending(), 4, "handed out before they decode");
            settle(&mut loader, &mut textures);
            for texture in loaded {
                assert!(
                    filled(&mut textures, texture),
                    "texture {}",
                    texture.index()
                );
            }
        }

        let mut inline = Loader::inline();
        for (mipmaps, rimless) in [
            (Mipmaps::None, false),
            (Mipmaps::AlphaWeighted, false),
            (Mipmaps::AlphaWeighted, true),
        ] {
            let making = Making {
                texels: mipmaps.into(),
                rimless,
                normals: Normals::None,
            };
            let texture = inline.load_paired(&mut textures, "b", path, read(3, 0), making);
            let texture = texture.expect("a handle");
            assert_eq!(inline.pending(), 0);
            assert!(filled(&mut textures, texture), "filled as it's added");
        }
    }

    /// A load and a reload alike give a PNG's transparent texels the colors beside them, so they
    /// don't rim its edges. A map keeps them, and so does a texture whose ID file says `exact`,
    /// unless it's a sheet.
    #[cfg(feature = "dev")]
    #[test]
    fn colors_load_without_rims_unless_kept_exact() {
        use crate::hot_reload::ReadTexture;
        use crate::package::Files;

        let scratch = crate::dirs::tests::Scratch::new("rims");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let (red, clear) = ([200, 40, 30, 255], [0, 0, 0, 0]);
        let rimless = [red, [200, 40, 30, 0]].concat();
        let kept = [red, clear].concat();
        let rgba = (png::ColorType::Rgba, png::BitDepth::Eight);
        let file = image::tests::png(rgba.0, rgba.1, 2, &kept, None);
        let id = "(\n    id: \"5f3c9a1e07b2d846\",\n    exact: true,\n)\n";
        std::fs::write(scratch.0.join("data.png.meta"), id).expect("an ID file");
        for (name, texels, expected) in [
            ("art.png", Texels::Color(Mipmaps::None), &rimless),
            ("data.png", Texels::Color(Mipmaps::None), &kept),
            ("a.surface.png", Texels::Map(Map::MetallicRoughness), &kept),
        ] {
            let path = scratch.0.join(name);
            std::fs::write(&path, &file).expect("a PNG");
            let read = || image::load_image(name, &path, &Files::default()).expect("its header");
            let sheet = Texels::Color(Mipmaps::AlphaWeighted);
            assert!(super::rimless(&path, &read(), sheet), "{name}");
            let job = Job {
                texture: Texture::WHITE,
                name: name.to_owned(),
                path: path.clone(),
                image: read(),
                levels: Some(texels),
                rimless: super::rimless(&path, &read(), texels),
                normals: Normals::None,
            };
            let loaded = decode(job).pixels.expect("pixels");
            assert_eq!(loaded[..8], expected[..], "{name}");
            let again = image::decode_texture(name, &path, read()).expect("pixels");
            let again = ReadTexture::of(name, &path, again, None).expect("read again");
            assert_eq!(again.image.pixels, loaded, "{name}");
        }
    }

    /// A metallic-roughness map's levels, made on a thread, widen by its normal map's spread:
    /// roughness 0.2 under normals tilted ±30° in a checker becomes 0.71 a level down.
    #[test]
    fn a_metallic_roughness_maps_levels_widen_by_its_normal_maps_spread() {
        let rgba8 = |pixels: Vec<[u8; 4]>| Image {
            size: [2, 2],
            pixels: pixels.concat(),
            format: Format::Rgba8,
        };
        let surface = rgba8(vec![[255, 51, 0, 255]; 4]);
        let [left, right] = [[191, 128, 255, 255], [64, 128, 255, 255]];
        let checker = rgba8(vec![left, right, right, left]);
        for (normals, roughness) in [(Normals::Widen(checker, 1.0), 181), (Normals::None, 51)] {
            let job = Job {
                texture: Texture::WHITE,
                name: "rough".to_owned(),
                path: PathBuf::from("assets/m.gltf"),
                image: surface.clone(),
                levels: Some(Texels::Map(gg_renderer::Map::MetallicRoughness)),
                rimless: false,
                normals,
            };
            let pixels = decode(job).pixels.expect("pixels");
            assert_eq!(pixels[16..], [255, roughness, 0, 255]);
        }
    }

    /// A texture whose header reads but whose rows don't decode still loads.
    ///
    /// Its handle is handed out. It warns when taken, or at once inline. It keeps its stand-in and
    /// stays unfilled.
    #[test]
    fn pixels_that_dont_decode_warn_and_keep_the_stand_in() {
        let logged = crate::testing::logged();
        let mut textures = Textures::default();
        let path = Path::new("assets/cut.png");
        for mut loader in [Loader::threaded(), Loader::inline()] {
            let cut = loader.load(&mut textures, "cut", path, read(2, 20), Mipmaps::None);
            let cut = cut.expect("a handle, as its header reads");
            settle(&mut loader, &mut textures);
            let codes: Vec<String> = logged.codes.try_iter().collect();
            assert_eq!(codes, ["asset.bad_texture"]);
            assert!(!filled(&mut textures, cut), "its stand-in kept");
            #[cfg(feature = "dev")]
            assert_eq!(loader.loaded_sha256(cut), None);
        }
    }

    /// A texture forgotten while its image decodes takes nothing of it. One thread decodes in
    /// order, so its image comes before the next's.
    #[test]
    fn a_texture_forgotten_while_decoding_takes_no_late_pixels() {
        let mut textures = Textures::default();
        let mut loader = Loader::on_threads(1);
        let path = Path::new("assets/a.png");
        let forgotten = loader.load(&mut textures, "a", path, read(64, 0), Mipmaps::None);
        let forgotten = forgotten.expect("a handle");
        let next = loader.load(&mut textures, "b", path, read(1, 0), Mipmaps::None);
        let next = next.expect("a handle");
        loader.forget(forgotten);
        assert_eq!(loader.pending(), 1);
        #[cfg(feature = "dev")]
        assert_eq!(loader.loaded_sha256(next), None);
        settle(&mut loader, &mut textures);
        assert!(filled(&mut textures, next));
        assert!(!filled(&mut textures, forgotten), "no late pixels");
        #[cfg(feature = "dev")]
        {
            assert_eq!(loader.loaded_sha256(forgotten), None);
            assert_eq!(
                loader.loaded_sha256(next),
                Some(gg_api::asset::sha256(&read(1, 0).pixels).as_str())
            );
        }
    }

    /// A decoding thread's panic resumes on the main thread when frames take.
    ///
    /// It does so even with several threads, where the other threads keep the channel open. Here
    /// levels are made of one pixel said to be 4 pixels square. That is a broken invariant that no
    /// file's image breaks.
    #[test]
    fn a_decode_that_panics_resumes_on_the_main_thread() {
        let mut textures = Textures::default();
        let mut loader = Loader::on_threads(2);
        let path = Path::new("assets/a.png");
        let image = Image {
            size: [4, 4],
            pixels: vec![9; 4],
            format: Format::Rgba8,
        };
        let texels = Texels::Color(Mipmaps::Averaged);
        let short = loader.load(&mut textures, "short", path, image, texels);
        short.expect("a handle");
        let until = Instant::now() + Duration::from_secs(30);
        let taken = panic::catch_unwind(AssertUnwindSafe(|| {
            while Instant::now() < until {
                thread::sleep(Duration::from_millis(1));
                loader.take(&mut textures);
            }
        }));
        assert!(taken.is_err(), "the panic resumed");
    }
}
