//! `gg-cook`: writes a game's package from its project, as the `cook` library says.
//! It prints what the package holds as lines of JSON, like `gg` prints.

use std::io::Write as _;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use gg_engine::cook::{Bake, Frame, Ink, Kind, Studio};
use gg_engine::math::Vec3;
use serde_json::json;

const USAGE: &str = "\
Usage: gg-cook <PROJECT> <PACKAGE>
       gg-cook bake <MODEL>... <SHEETS> [--look NAME] [--assets DIR] [OPTIONS]

Cooks the game's project in the directory PROJECT, which holds its `project.ron`, into the package
at PACKAGE, which a build of the game without `dev` runs from as `<executable>.ggpk` beside its
executable, or as `--package <PATH>` names it: the files under its asset root that its runs load,
textures compressed to BC7, models' meshes optimized with levels of detail and their images
compressed, fonts checked, shaders compiled to SPIR-V, the rest as they are, and
each asset's ID. It leaves out an image that only models name, unless the manifest's `textures`
names it for code or mods that load it. Prints a line of JSON for each file the package holds,
its path, kind, ID and size once read; one, `cook.model_images`, for the images it left out; then
one for the package, whose own size is smaller, as it compresses what it can; and an error as a line
of JSON on stderr.

`bake` draws the glTF models on the GPU into sprite sheets, every cell framed alike: SHEETS.png of
their colors, SHEETS.normal.png of their normals and SHEETS.surface.png of their occlusion,
roughness and metalness. With a light, SHEETS.shadow.png of their shadows on the ground; where a
material emits, SHEETS.glow.png; where one is named `..._tint`, SHEETS.tint.png. SHEETS.sheet
describes them (gg-api's `Sheet`). A model is a column of cells, row k facing k of the directions
counterclockwise from its front. If a model has clips, its cells are their frames instead, clip by
clip, which SHEETS.sheet names. It prints a line of JSON of the files and the description.

  --look NAME               A look's camera, scale, directions, light, studio and ink:
                            DIR/looks/NAME.ron, else a built-in one (`iso`, `oblique`, `side`). DIR
                            is `--assets`, `.` by default. The options below change what it sets.
  --directions N            Rows a model faces, 8 by default
  --front DEGREES           Where row 0 faces, counterclockwise from the ground's +X, 0 by default;
                            -90 is the model as made
  --rate N                  Frames a second drawn of clips, 12 by default
  --pitch DEGREES           How far the view looks down, 30 by default
  --yaw DEGREES             How far it turns about the ground's up, 45 by default
  --y-scale X               What screen y is stretched by, 1 by default
  --pixels-per-metre X      A fixed scale; without one, the models fit a cell of `--cell` pixels,
                            128 by default
  --tile METRES             Cells framed round a square of ground that tiles, not the origin; in a
                            level view, a wall's square, standing on the origin
  --strip METRES            A backdrop's layer this wide, which repeats across
  --light X,Y,Z             Toward the key light, in the view's axes, for shadows; `none` for
                            none
  --gutter PIXELS           Pixels round each cell repeating its edge, 0 by default
  --columns N               Models across the sheets before the next row, all by default

Exits 0 once the package or sheets are written, 1 on an error, and 2 on bad arguments.";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print(USAGE);
        return ExitCode::SUCCESS;
    }
    gg_core::log::init_tool();
    if args.first().is_some_and(|arg| arg == "bake") {
        return bake(&args[1..]);
    }
    let [project, package] = <[_; 2]>::try_from(args).unwrap_or_else(|_| {
        let error = json!({"error": {"code": cook::codes::COOK_ARGS.as_str(), "message": "gg-cook takes a project's directory and a package's path; `gg-cook --help` says more"}});
        #[expect(clippy::let_underscore_must_use, reason = "a closed stderr leaves nowhere to report to")]
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        std::process::exit(2);
    });
    let (project, package) = (PathBuf::from(project), PathBuf::from(package));
    let start = Instant::now();
    // Files cook on the job system's threads.
    let threads = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
    let cooked = gg_engine::jobs::start(threads).and_then(|()| cook::cook(&project, &package));
    let cook::Cook { cooked, left_out } = match cooked {
        Ok(cook) => cook,
        Err(error) => {
            let error =
                json!({"error": {"code": error.code().as_str(), "message": format!("{error:#}")}});
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a closed stderr leaves nowhere to report to"
            )]
            let _ = writeln!(std::io::stderr().lock(), "{error}");
            return ExitCode::FAILURE;
        }
    };
    for cooked in &cooked {
        let kind = match cooked.kind {
            Kind::File => "file",
            Kind::Font => "font",
            Kind::Shader => "shader",
            Kind::Texture => "texture",
            Kind::Model => "model",
            Kind::Sheet => "sheet",
        };
        let id = cooked.id.map(|id| format!("{id:016x}"));
        let line = json!({"cooked": cooked.path, "kind": kind, "id": id, "bytes": cooked.bytes});
        print(&line.to_string());
    }
    if !left_out.is_empty() {
        let images = match left_out.len() {
            1 => "1 image".to_owned(),
            n => format!("{n} images"),
        };
        let message = format!(
            "left out {images} that only models name, because each model holds its images. Code \
             or a mod that loads one fails to find it; the manifest's `textures` keeps it"
        );
        let info = json!({"info": {"code": cook::codes::COOK_MODEL_IMAGES.as_str(), "message": message, "paths": left_out}});
        print(&info.to_string());
    }
    let bytes = std::fs::metadata(&package).map_or(0, |file| file.len());
    let ms = start.elapsed().as_millis() as u64;
    let line = json!({"package": package, "files": cooked.len(), "bytes": bytes, "ms": ms});
    print(&line.to_string());
    ExitCode::SUCCESS
}

/// Runs `bake` with its arguments: models, the sheets' path without its extension, and options.
fn bake(args: &[std::ffi::OsString]) -> ExitCode {
    let bad = |message: String| {
        let error = json!({"error": {"code": cook::codes::COOK_ARGS.as_str(), "message": message}});
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a closed stderr leaves nowhere to report to"
        )]
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        ExitCode::from(2)
    };
    let failed = |code: &str, message: String| {
        let error = json!({"error": {"code": code, "message": message}});
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a closed stderr leaves nowhere to report to"
        )]
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        ExitCode::FAILURE
    };
    let mut flags = Vec::new();
    let mut paths = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(flag) = arg.to_str().filter(|arg| arg.starts_with("--")) else {
            paths.push(PathBuf::from(arg));
            continue;
        };
        let Some(value) = args.next().and_then(|value| value.to_str()) else {
            return bad(format!("{flag} takes a value"));
        };
        flags.push((flag, value));
    }
    // A look first, so the other options change what it sets.
    let assets = (flags.iter().find(|(flag, _)| *flag == "--assets"))
        .map_or_else(|| PathBuf::from("."), |(_, dir)| PathBuf::from(dir));
    let mut options = Bake::default();
    let look = flags
        .iter()
        .find(|(flag, _)| *flag == "--look")
        .map(|(_, name)| *name);
    if let Some(name) = look {
        let look = match gg_api::Look::find(&assets, name) {
            Ok(look) => look,
            Err(failure) => return failed(&failure.code, failure.message),
        };
        options = Bake {
            directions: look.directions,
            pitch: gg_engine::math::to_radians(look.pitch),
            yaw: gg_engine::math::to_radians(look.yaw),
            y_scale: look.y_scale(),
            pixels_per_metre: Some(look.pixels_per_metre),
            front: gg_engine::math::to_radians(look.front),
            light: Some(Vec3::from(look.light)),
            studio: look.studio.map(|studio| Studio {
                amount: studio.amount,
                toward: Vec3::from(look.light),
                key: Vec3::from(studio.key.light()),
                above: Vec3::from(studio.above.light()),
                below: Vec3::from(studio.below.light()),
                rim: (studio.rim).map_or(Vec3::ZERO, |rim| Vec3::from(rim.light())),
            }),
            ink: look.ink.map(|ink| Ink {
                color: ink.color.0,
                width: ink.width,
                creases: ink.creases,
            }),
            ..options
        };
    }
    for &(flag, value) in &flags {
        let number = || {
            value
                .parse::<f32>()
                .ok()
                .filter(|number| number.is_finite())
        };
        let degrees = || number().map(gg_engine::math::to_radians);
        let parsed = match flag {
            "--look" | "--assets" => Some(()),
            "--directions" => value.parse().ok().map(|n| options.directions = n),
            "--cell" => value.parse().ok().map(|n| options.cell = n),
            "--pitch" => degrees().map(|angle| options.pitch = angle),
            "--yaw" => degrees().map(|angle| options.yaw = angle),
            "--front" => degrees().map(|angle| options.front = angle),
            "--rate" => number().map(|rate| options.rate = rate),
            "--y-scale" => number().map(|scale| options.y_scale = scale),
            "--pixels-per-metre" => number().map(|scale| options.pixels_per_metre = Some(scale)),
            "--tile" => number().map(|side| options.frame = Frame::Tile(side)),
            "--strip" => number().map(|width| options.frame = Frame::Strip(width)),
            "--gutter" => value.parse().ok().map(|n| options.gutter = n),
            "--columns" => value.parse().ok().map(|n| options.columns = n),
            "--light" if value == "none" => {
                options.light = None;
                Some(())
            }
            "--studio" if value == "none" => {
                options.studio = None;
                Some(())
            }
            "--ink" if value == "none" => {
                options.ink = None;
                Some(())
            }
            "--light" => parse_light(value).map(|light| options.light = Some(light)),
            _ => {
                return bad(format!(
                    "`bake` has no option {flag}; `gg-cook --help` says more"
                ));
            }
        };
        if parsed.is_none() {
            return bad(format!("{flag}'s value {value} isn't one it takes"));
        }
    }
    let Some(sheets) = paths.pop().filter(|_| !paths.is_empty()) else {
        return bad(
            "`gg-cook bake` takes models and the sheets' path; `gg-cook --help` says more".into(),
        );
    };
    let models: Vec<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
    let baked = match gg_engine::cook::bake(&models, &options) {
        Ok(baked) => baked,
        Err(error) => return failed(error.code().as_str(), format!("{error:#}")),
    };
    let name = sheets
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let name = name.unwrap_or_default();
    let maps = [
        ("color", Some(&baked.colors)),
        ("normal", Some(&baked.normals)),
        ("surface", Some(&baked.surfaces)),
        ("shadow", baked.shadows.as_ref()),
        ("glow", baked.glows.as_ref()),
        ("tint", baked.tints.as_ref()),
    ];
    let mut written = Vec::new();
    let mut drawn = Vec::new();
    for (map, pixels) in maps {
        let Some(pixels) = pixels else {
            continue;
        };
        let file = match map {
            "color" => format!("{name}.png"),
            map => format!("{name}.{map}.png"),
        };
        let path = sheets.with_file_name(file);
        if let Err(error) = std::fs::write(&path, gg_engine::cook::png(pixels, baked.size)) {
            return failed(
                cook::codes::COOK_WRITE.as_str(),
                format!("can't write {}: {error}", path.display()),
            );
        }
        written.push(path);
        drawn.push(map.to_owned());
    }
    let stem = |path: &std::path::Path| {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
        stem.unwrap_or_default()
    };
    let sheet = gg_api::Sheet {
        look: look.map(str::to_owned),
        models: models.iter().map(|model| stem(model)).collect(),
        maps: drawn,
        size: baked.size,
        cell: baked.cell,
        gutter: baked.gutter,
        columns: baked.columns,
        directions: baked.directions,
        tile: match options.frame {
            Frame::Tile(side) => Some(side),
            Frame::Pivot | Frame::Strip(_) => None,
        },
        pixels_per_metre: baked.pixels_per_metre,
        y_scale: options.y_scale,
        span: baked.span,
        pivot: baked.pivot.to_array(),
        camera: options.camera().to_array(),
        glow: baked.glow,
        repeats: match options.frame {
            Frame::Strip(width) => Some(width),
            Frame::Pivot | Frame::Tile(_) => None,
        },
        crisp: false,
        clips: (baked.clips.iter())
            .map(|clip| gg_api::SheetClip {
                model: stem(models[clip.model]),
                name: clip.name.clone(),
                first: clip.first,
                frames: clip.frames,
                rate: clip.rate,
                loops: clip.loops,
            })
            .collect(),
    };
    let path = sheets.with_file_name(format!("{name}.{}", gg_api::Sheet::EXTENSION));
    if let Err(error) = std::fs::write(&path, sheet.text()) {
        return failed(
            cook::codes::COOK_WRITE.as_str(),
            format!("can't write {}: {error}", path.display()),
        );
    }
    written.push(path);
    let line = json!({
        "baked": paths,
        "sheets": written,
        "sheet": sheet,
    });
    print(&line.to_string());
    ExitCode::SUCCESS
}

/// Parses `--light`'s `x,y,z` vector, rejecting non-finite components or extra values.
fn parse_light(value: &str) -> Option<Vec3> {
    let axes: Vec<f32> = value
        .split(',')
        .map(|axis| axis.trim().parse::<f32>().ok().filter(|n| n.is_finite()))
        .collect::<Option<_>>()?;
    <[f32; 3]>::try_from(axes).ok().map(Vec3::from)
}

/// Prints `line` on stdout, ignoring a stdout that's gone, as when piped into `head`.
fn print(line: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stdout, as when piped into head, leaves nowhere to print"
    )]
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_light_rejects_non_finite_values() {
        assert_eq!(parse_light("1, 0.5, -2"), Some(Vec3::new(1.0, 0.5, -2.0)));
        for bad in [
            "NaN,0,1",
            "0,inf,1",
            "0,-inf,1",
            "1,NaN,2,3",
            "1,2",
            "1,2,3,4",
        ] {
            assert_eq!(parse_light(bad), None, "{bad}");
        }
    }
}
