gg_diag::codes! {
    /// The Blender scripts' folder has no `serve.py`.
    ART_NO_SCRIPTS = "art.no_scripts";
    /// The user's folders can't be told: HOME, or LOCALAPPDATA on Windows, is unset.
    ART_NO_HOME = "art.no_home";
    /// No Blender was found where it was looked for.
    ART_NO_BLENDER = "art.no_blender";
    /// The Blender found is older than workers need.
    ART_OLD_BLENDER = "art.old_blender";
    /// A worker's Blender didn't start, or didn't listen within 2 minutes.
    ART_START_FAILED = "art.start_failed";
    /// No worker runs, or none listens on the port asked for.
    ART_NO_WORKER = "art.no_worker";
    /// Every worker is running a request.
    ART_BUSY = "art.busy";
    /// A script for a worker to run can't be read.
    ART_READ = "art.read";
    /// A worker's script raised, with what it printed.
    ART_SCRIPT = "art.script";
    /// A worker didn't answer in time, and may still be running the request.
    ART_TIMEOUT = "art.timeout";
    /// A worker refused or dropped a request, or answered what isn't JSON.
    ART_CRASHED = "art.crashed";
    /// A worker refused its token.
    ART_REFUSED = "art.refused";
    /// A worker didn't quit, and isn't killed: its start time is unknown, or it outlived a kill.
    ART_UNKILLABLE = "art.unkillable";
    /// A worker's files can't be read or written.
    ART_IO = "art.io";
    /// There's no Craft app of that name.
    CRAFT_NO_APP = "craft.no_app";
    /// A Craft app isn't installed where it was looked for.
    CRAFT_MISSING = "craft.missing";
    /// A Craft app didn't start, or didn't come to take requests.
    CRAFT_START = "craft.start";
    /// A Craft app stopped taking requests.
    CRAFT_GONE = "craft.gone";
    /// A Craft app didn't answer a request in time.
    CRAFT_TIMEOUT = "craft.timeout";
    /// A Craft app answered a request with an error.
    CRAFT_ERROR = "craft.error";
    /// A Craft app's tool reported that it failed.
    CRAFT_FAILED = "craft.failed";
    /// A Craft app's image can't be saved.
    CRAFT_IMAGE = "craft.image";
    /// Craft steps aren't a JSON array of tools and their args.
    CRAFT_STEPS = "craft.steps";
    /// A recipe, stamp, output or folder of recipes can't be read.
    RECIPE_READ = "recipe.read";
    /// A recipe's text isn't a recipe's, or its stages don't check.
    RECIPE_BAD = "recipe.bad";
    /// A recipe's stamp can't be written.
    RECIPE_WRITE = "recipe.write";
    /// A file a recipe reads or writes can't be read to hash.
    RECIPE_MISSING = "recipe.missing";
    /// A picture can't be read, or isn't a PNG of 8 bits a channel or fewer.
    PIXEL_READ = "pixel.read";
    /// A picture can't be written.
    PIXEL_WRITE = "pixel.write";
    /// A color isn't `#` and six hex digits.
    PIXEL_COLOR = "pixel.color";
    /// Pixel passes with an alpha of 0, or colors or normals of 0 or past 256.
    PIXEL_BAD = "pixel.bad";
    /// A pixel stage's sheet has no description that reads.
    PIXEL_NO_SHEET = "pixel.no_sheet";
    /// A picture's size isn't its color map's.
    PIXEL_SIZE = "pixel.size";
    /// A drawing can't be read.
    PX_READ = "px.read";
    /// A drawing's text, or what it names, is wrong.
    PX_BAD = "px.bad";
    /// A drawing's base doesn't read, or isn't a whole number of times finer.
    PX_BASE = "px.base";
    /// A drawing's part or outline reaches past its frame.
    PX_CUT = "px.cut";
    /// A drawing's color or frame is never shown.
    PX_UNUSED = "px.unused";
    /// A single pixel stands apart from every other of its color.
    PX_STRAY = "px.stray";
    /// Much of a frame is in clusters of one or two pixels.
    PX_NOISE = "px.noise";
    /// A curve's steps lengthen and shorten out of order.
    PX_JAGGED = "px.jagged";
    /// An outline fills the corners of some of its steps only.
    PX_CORNERS = "px.corners";
    /// A shape darkens toward every edge instead of away from a light.
    PX_PILLOW = "px.pillow";
    /// Strips of neighboring shades end at the same pixels.
    PX_BANDING = "px.banding";
    /// A ramp isn't in order, its steps don't show, or it keeps one hue.
    PX_RAMP = "px.ramp";
    /// Two colors are too close to tell apart.
    PX_NEAR = "px.near";
    /// A frame has more colors than pixel art needs.
    PX_COLORS = "px.colors";
    /// Pixels of a clip change for one frame and back.
    PX_FLICKER = "px.flicker";
    /// A clip's shape grows or shrinks between two frames.
    PX_VOLUME = "px.volume";
    /// A view of no pictures, at a scale out of range, or of a sheet its picture doesn't match.
    VIEW_BAD = "view.bad";
    /// A sprite is cut off at its cell's side.
    VIEW_CUT = "view.cut";
    /// A cell has nothing opaque in it.
    VIEW_EMPTY = "view.empty";
    /// A sprite is close in color to the picture behind it.
    VIEW_FAINT = "view.faint";
    /// A sprite's lightness barely varies, so it reads as a cutout.
    VIEW_FLAT = "view.flat";
    /// A clip's step between two frames is far larger than its others.
    VIEW_JUMP = "view.jump";
    /// A tile set's pieces or a backdrop's sides don't meet.
    VIEW_SEAM = "view.seam";
    /// A clip's frames are alike.
    VIEW_STILL = "view.still";
    /// A model can't be read, or isn't glTF 2.0's binary or JSON form.
    LINT_READ = "lint.read";
    /// A model's glTF version isn't 2.0.
    LINT_VERSION = "lint.version";
    /// A model has cameras, which the engine ignores.
    LINT_EXTRA = "lint.extra";
    /// A model requires glTF extensions the engine doesn't read.
    LINT_REQUIRED = "lint.required";
    /// A model uses glTF extensions the engine ignores.
    LINT_IGNORED = "lint.ignored";
    /// A model names files beside it instead of holding them.
    LINT_EXTERNAL = "lint.external";
    /// A model's image isn't a multiple of 4 a side, or is past 8,192.
    LINT_TEXTURE = "lint.texture";
    /// A model's material blends, which bakes and the engine draw unsorted.
    LINT_BLEND = "lint.blend";
    /// A model's scene draws no mesh.
    LINT_EMPTY = "lint.empty";
    /// A model's size is outside 0.05 to 50 m, so its units are likely wrong.
    LINT_SIZE = "lint.size";
    /// A model reaches below its origin.
    LINT_BELOW = "lint.below";
    /// A model draws past 100,000 triangles, heavy for a sprite's bake or a game's draw.
    LINT_TRIANGLES = "lint.triangles";
    /// A model's primitive draws other than triangles.
    LINT_MODE = "lint.mode";
    /// A model's primitive has no normals, so it draws flat.
    LINT_NO_NORMALS = "lint.no_normals";
    /// A model's material samples a texture by coordinates its primitive hasn't.
    LINT_NO_UVS = "lint.no_uvs";
    /// A model's primitive has a normal map but no tangents.
    LINT_NO_TANGENTS = "lint.no_tangents";
}
