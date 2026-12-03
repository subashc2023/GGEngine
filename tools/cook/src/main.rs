//! `gg-cook`: writes a game's package from its project, as the `cook` library says.
//! It prints what the package holds as lines of JSON, like `gg` prints.

use std::io::Write as _;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use gg_engine::cook::{Bake, Kind};
use serde_json::json;

const USAGE: &str = "\
Usage: gg-cook <PROJECT> <PACKAGE>
       gg-cook bake <MODEL> <SHEETS> [--directions N] [--cell PIXELS] [--pitch DEGREES] [--yaw DEGREES]

Cooks the game's project in the directory PROJECT, which holds its `project.ron`, into the package
at PACKAGE, which a build of the game without `dev` runs from as `<executable>.ggpk` beside its
executable, or as `--package <PATH>` names it: the files under its asset root that its runs load,
textures compressed to BC7, models' meshes optimized with levels of detail and their images
compressed, fonts baked into their fields, shaders compiled to SPIR-V, the rest as they are, and
each asset's ID. It leaves out an image that only models name, unless the manifest's `textures`
names it for code or mods that load it. Prints a line of JSON for each file the package holds,
its path, kind, ID and size; one, `cook.model_images`, for the images it left out; then one for
the package; and an error as a line of JSON on stderr.

`bake` draws the glTF model at MODEL on the GPU, as an isometric game sees it, into sprite sheets:
SHEETS.png of its colors, SHEETS.normal.png of its normals and SHEETS.surface.png of its occlusion,
roughness and metalness, each a 128-pixel cell (`--cell`) for each of 8 directions (`--directions`)
down, row k facing k of them counterclockwise from the ground's +X. It sees as from 30 degrees
above level (`--pitch`), turned 45 degrees about the ground's up (`--yaw`). It prints a line of JSON
of what shows them: the sheets, a sprite's `span` (its scale), a billboard's `pivot`, and the
`camera` rotation to see them from.

Exits 0 once the package or sheets are written, 1 on an error, and 2 on bad arguments.";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print(USAGE);
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|arg| arg == "bake") {
        return bake(&args[1..]);
    }
    let [project, package] = <[_; 2]>::try_from(args).unwrap_or_else(|_| {
        let error = json!({"error": {"code": "cook.args", "message": "gg-cook takes a project's directory and a package's path; `gg-cook --help` says more"}});
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        std::process::exit(2);
    });
    let (project, package) = (PathBuf::from(project), PathBuf::from(package));
    let start = Instant::now();
    // Files cook on the job system's threads, and fonts bake there as a run's do.
    let threads = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
    let cooked = gg_engine::jobs::start(threads).and_then(|()| cook::cook(&project, &package));
    let cook::Cook { cooked, left_out } = match cooked {
        Ok(cook) => cook,
        Err(error) => {
            let error = json!({"error": {"code": error.code(), "message": format!("{error:#}")}});
            let _ = writeln!(std::io::stderr().lock(), "{error}");
            return ExitCode::FAILURE;
        }
    };
    let mut bytes = 0;
    for cooked in &cooked {
        bytes += cooked.bytes;
        let kind = match cooked.kind {
            Kind::File => "file",
            Kind::Font => "font",
            Kind::Shader => "shader",
            Kind::Texture => "texture",
            Kind::Model => "model",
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
        let info =
            json!({"info": {"code": "cook.model_images", "message": message, "paths": left_out}});
        print(&info.to_string());
    }
    let ms = start.elapsed().as_millis() as u64;
    let line = json!({"package": package, "files": cooked.len(), "bytes": bytes, "ms": ms});
    print(&line.to_string());
    ExitCode::SUCCESS
}

/// Runs `bake` with its arguments: a model, the sheets' path without its extension, and options.
fn bake(args: &[std::ffi::OsString]) -> ExitCode {
    let bad = |message: String| {
        let error = json!({"error": {"code": "cook.args", "message": message}});
        let _ = writeln!(std::io::stderr().lock(), "{error}");
        ExitCode::from(2)
    };
    let mut options = Bake::default();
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
        let degrees = || value.parse::<f32>().ok().map(gg_engine::math::to_radians);
        let parsed = match flag {
            "--directions" => value.parse().ok().map(|n| options.directions = n),
            "--cell" => value.parse().ok().map(|n| options.cell = n),
            "--pitch" => degrees().map(|angle| options.pitch = angle),
            "--yaw" => degrees().map(|angle| options.yaw = angle),
            _ => {
                return bad(format!(
                    "`bake` has no option {flag}; `gg-cook --help` says more"
                ));
            }
        };
        if parsed.is_none() {
            return bad(format!("{flag}'s value {value} isn't a number it takes"));
        }
    }
    let [model, sheets] = <[_; 2]>::try_from(paths).unwrap_or_else(|_| {
        let message =
            "`gg-cook bake` takes a model and the sheets' path; `gg-cook --help` says more";
        let _ = bad(message.into());
        std::process::exit(2);
    });
    let baked = match gg_engine::cook::bake(&model, &options) {
        Ok(baked) => baked,
        Err(error) => {
            let error = json!({"error": {"code": error.code(), "message": format!("{error:#}")}});
            let _ = writeln!(std::io::stderr().lock(), "{error}");
            return ExitCode::FAILURE;
        }
    };
    let name = sheets
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let name = name.unwrap_or_default();
    let mut written = Vec::new();
    for (suffix, pixels) in [
        ("png", &baked.colors),
        ("normal.png", &baked.normals),
        ("surface.png", &baked.surfaces),
    ] {
        let path = sheets.with_file_name(format!("{name}.{suffix}"));
        if let Err(error) = std::fs::write(&path, gg_engine::cook::png(pixels, baked.size)) {
            let message = format!("can't write {}: {error}", path.display());
            let error = json!({"error": {"code": "cook.write", "message": message}});
            let _ = writeln!(std::io::stderr().lock(), "{error}");
            return ExitCode::FAILURE;
        }
        written.push(path);
    }
    let camera = options.camera().to_array();
    let line = json!({
        "baked": model,
        "sheets": written,
        "size": baked.size,
        "cell": options.cell,
        "directions": options.directions,
        "span": baked.span,
        "pivot": baked.pivot.to_array(),
        "camera": camera,
    });
    print(&line.to_string());
    ExitCode::SUCCESS
}

/// Prints `line` on stdout, ignoring a stdout that's gone, as when piped into `head`.
fn print(line: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}
