use super::*;
use crate::dirs::tests::Scratch;

/// `size` of RGBA8 `pixels` as a PNG's file at `path`.
fn texture(path: &Path, pixels: &[u8], size: [u32; 2]) {
    fs::write(path, png(pixels, size)).expect("written");
}

/// A texture twice as wide as high, its left half opaque red and its right half clear.
fn halves(path: &Path) {
    let mut pixels = Vec::new();
    for _ in 0..128 {
        for x in 0..256 {
            pixels.extend(if x < 128 {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 0]
            });
        }
    }
    texture(path, &pixels, [256, 128]);
}

/// A texture shrinks to fit, its clear half keeping its color out of the opaque one's edge, and
/// it's kept until the file changes.
#[test]
fn a_texture_shrinks_and_is_kept_until_it_changes() {
    let scratch = Scratch::new("thumbnail-texture");
    fs::create_dir_all(&scratch.0).expect("made");
    let path = scratch.0.join("halves.png");
    halves(&path);
    let mut thumbnails = Thumbnails::in_dir(Some(scratch.0.join("cache")));
    let drawn = thumbnails
        .of(&path, 64)
        .expect("drawn")
        .expect("a texture's");
    assert_eq!(drawn.size, [64, 32]);
    let at = |thumbnail: &Thumbnail, x: usize, y: usize| -> [u8; 4] {
        let i = (y * thumbnail.size[0] as usize + x) * 4;
        thumbnail.pixels[i..i + 4].try_into().expect("a pixel")
    };
    assert_eq!(at(&drawn, 0, 0), [255, 0, 0, 255]);
    assert_eq!(at(&drawn, 31, 16), [255, 0, 0, 255]);
    assert_eq!(at(&drawn, 63, 31)[3], 0);
    assert_eq!(drawn.files.len(), 1);
    assert!(drawn.is_current());

    // Kept: a PNG put in its place is what's given.
    let kept = fs::read_dir(scratch.0.join("cache"))
        .expect("kept")
        .map(|entry| entry.expect("listed").path())
        .find(|path| path.extension() == Some("png".as_ref()))
        .expect("a kept PNG");
    texture(&kept, &[0, 255, 0, 255].repeat(64 * 32), [64, 32]);
    let again = thumbnails
        .of(&path, 64)
        .expect("kept")
        .expect("a texture's");
    assert_eq!(at(&again, 0, 0), [0, 255, 0, 255]);
    // Another side draws again.
    let other = thumbnails
        .of(&path, 32)
        .expect("drawn")
        .expect("a texture's");
    assert_eq!((other.size, at(&other, 0, 0)), ([32, 16], [255, 0, 0, 255]));

    // Changed, it's drawn again.
    texture(&path, &[0, 0, 0, 255].repeat(4), [2, 2]);
    assert!(!again.is_current());
    let changed = thumbnails
        .of(&path, 64)
        .expect("drawn")
        .expect("a texture's");
    assert_eq!(changed.size, [64, 64]);
    assert_eq!(at(&changed, 63, 63), [0, 0, 0, 255]);
}

/// A texture smaller than the side grows by a whole number of times, each pixel a square.
#[test]
fn a_small_texture_grows_in_squares() {
    let pixels = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]].concat();
    let (grown, size) = shrunk(&pixels, [3, 1], 64);
    assert_eq!(size, [63, 21]);
    let at = |x: usize, y: usize| &grown[(y * 63 + x) * 4..(y * 63 + x) * 4 + 4];
    assert_eq!(
        (at(20, 20), at(21, 0), at(62, 10)),
        (&pixels[..4], &pixels[4..8], &pixels[8..])
    );
}

/// Only textures, models and sounds have thumbnails, and a texture that doesn't decode says so.
#[test]
fn only_textures_models_and_sounds_are_drawn() {
    let scratch = Scratch::new("thumbnail-kinds");
    fs::create_dir_all(&scratch.0).expect("made");
    let mut thumbnails = Thumbnails::in_dir(None);
    for name in ["a.ttf", "a.prefab", "a.ui", "a.txt", "a.png.meta"] {
        assert!(!has_thumbnail(Path::new(name)), "{name}");
        let path = scratch.0.join(name);
        fs::write(&path, "x").expect("written");
        assert_eq!(
            thumbnails.of(&path, 64).expect("no thumbnail"),
            None,
            "{name}"
        );
    }
    for name in [
        "a.PNG", "a.jpg", "a.glb", "a.gltf", "a.wav", "a.OGG", "a.flac", "a.mp3", "a.sound",
    ] {
        assert!(has_thumbnail(Path::new(name)), "{name}");
    }
    let bad = scratch.0.join("bad.png");
    fs::write(&bad, "not a PNG").expect("written");
    let error = thumbnails.of(&bad, 64).expect_err("not a PNG");
    assert_eq!(error.code(), "asset.bad_texture");
    let missing = thumbnails
        .of(&scratch.0.join("gone.png"), 64)
        .expect_err("no file");
    assert_eq!(missing.code(), "thumbnail.unread");
    let side = thumbnails.of(&bad, 0).expect_err("no side");
    assert_eq!(side.code(), "bake.options");
}

/// A sound's thumbnail is its whole spectrogram, square.
#[test]
fn a_sounds_thumbnail_is_its_spectrogram() {
    let scratch = Scratch::new("thumbnail-sound");
    fs::create_dir_all(&scratch.0).expect("made");
    let path = scratch.0.join("buzz.wav");
    let samples: Vec<i16> = (0..4800)
        .map(|i| if i / 24 % 2 == 0 { 8000 } else { -8000 })
        .collect();
    fs::write(&path, crate::audio::tests::wav(&samples)).expect("written");
    let mut thumbnails = Thumbnails::in_dir(None);
    let drawn = thumbnails.of(&path, 32).expect("drawn").expect("a sound's");
    let sound =
        crate::DecodedSound::decode(&path, fs::read(&path).expect("read")).expect("decoded");
    assert_eq!(drawn.pixels, sound.draw([32, 32], sound.whole()).pixels);
    assert_eq!(drawn.size, [32, 32]);
    // A sound file's take 0, kept until its recording changes too.
    let file = scratch.0.join("zap.sound");
    let text = r#"Sound(seconds: 0.1, variants: 2, layers: [Recording(file: "buzz.wav")])"#;
    fs::write(&file, text).expect("written");
    let drawn = thumbnails
        .of(&file, 32)
        .expect("drawn")
        .expect("a sound file's");
    assert_eq!(drawn.pixels, sound.draw([32, 32], sound.whole()).pixels);
    let files: Vec<&Path> = drawn.files.iter().map(|(path, _)| path.as_path()).collect();
    assert_eq!(files, [file.as_path(), path.as_path()]);
}

/// A model, the fox, skinned, draws at rest: centered, filling the square across or down, covering
/// none of its corners. Its files are its own, then those it names.
#[test]
#[cfg_attr(gg_skip_gpu_tests, ignore = "GG_SKIP_GPU_TESTS is set")]
fn a_skinned_model_draws_at_rest() {
    let fox = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/models/fox/Fox.gltf");
    // Alone among this binary's tests, it draws, so `gg gates` leaves the turn to it.
    let _turn = gg_core::gpu_turn::GpuTurn::take(|| {}).expect("the GPU's turn");
    let mut thumbnails = Thumbnails::in_dir(None);
    let drawn = thumbnails.of(&fox, 64).expect("drawn").expect("a model's");
    assert_eq!(drawn.size, [64, 64]);
    let names: Vec<_> = (drawn.files.iter())
        .map(|(path, _)| {
            path.file_name()
                .expect("named")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(names, ["Fox.gltf", "Texture.png", "Fox.bin"]);
    let alpha = |x: usize, y: usize| drawn.pixels[(y * 64 + x) * 4 + 3];
    for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
        assert_eq!(alpha(x, y), 0, "corner {x}, {y} is empty");
    }
    let column = |x: usize| (0..64).any(|y| alpha(x, y) == 255);
    let row = |y: usize| (0..64).any(|x| alpha(x, y) == 255);
    assert!(column(3) && column(60) || row(3) && row(60));
    // Again, on the same renderer.
    let again = thumbnails.of(&fox, 64).expect("drawn").expect("a model's");
    assert_eq!(again.pixels, drawn.pixels);
}
