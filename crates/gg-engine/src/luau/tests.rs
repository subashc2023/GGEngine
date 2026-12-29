use std::fs;

use gg_core::math::DVec3;
use gg_core::math::{Quat, Vec3, libm};
use gg_world::WorldInternal;
use mlua::Value as Lua_;

use super::api::{NAMES, PRINTED, printed};
use super::compile::check;
use super::fields::{handle, set};
#[cfg(feature = "dev")]
use super::host::lent;
use super::*;
use crate::dirs::tests::Scratch;
use crate::edits::{Done, Edit};
use crate::happenings::WorldHappenings;
use crate::player_input::WorldInputInternal;
use crate::reflect::Reflect;
use crate::{Component, Transform, WorldClock, WorldNavigation};

/// A Rust component that scripts reach, with a field of each kind they do.
#[derive(Clone, Component)]
struct Mover {
    angle: f32,
    speed: f64,
    steps: u32,
    on: bool,
    at: Vec3,
    turn: Quat,
    target: Option<Entity>,
    label: String,
    gait: Tempo,
    /// A kind scripts can't reach: no handle.
    path: Vec<f32>,
}

/// An enum whose variants have no fields, which scripts reach by name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub(super) enum Tempo {
    #[default]
    Walk,
    Run,
}

impl Mover {
    fn new() -> Self {
        Self {
            angle: 0.25,
            speed: 1.0,
            steps: 0,
            on: false,
            at: Vec3::ZERO,
            turn: Quat::IDENTITY,
            target: None,
            label: String::new(),
            gait: Tempo::Walk,
            path: Vec::new(),
        }
    }
}

/// Spins a mover, and counts its ticks in its own fields.
const SPIN: &str = r#"
local Mover = gg.component("Mover")
local Spin = gg.declare("Spin", {
    rate = 2,
    count = 0,
    on = true,
    toward = vector.create(1, 2, 3),
    other = gg.entity,
})

function Spin.tick(entity, dt)
    entity[Mover.angle] = entity[Mover.angle] + entity[Spin.rate] * dt
    entity[Mover.steps] = entity[Mover.steps] + 1
    entity[Mover.on] = entity[Spin.on]
    entity[Mover.at] = entity[Mover.at] + entity[Spin.toward]
    entity[Mover.turn] = gg.quat.from_rotation_z(entity[Mover.angle])
    entity[Mover.target] = entity
    entity[Spin.count] = entity[Spin.count] + 1
    entity[Spin.other] = entity[Mover.target]
end

return Spin
"#;

/// A context rooted at `dir` with `Mover` registered, and a host that has loaded `scripts` (path
/// in `dir`, text). Each script is written to its path first.
fn loaded(dir: &Scratch, scripts: &[(&str, &str)]) -> (Context, Scripts) {
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let mut host = Scripts::new().expect("Luau starts");
    for (name, text) in scripts {
        let path = dir.0.join(name);
        fs::write(&path, text).expect("written");
        host.load(&mut cx, &path).expect("the script loads");
    }
    (cx, host)
}

/// What loading `text` as the script `scripts/refused.luau` fails with.
fn refused(name: &str, text: &str) -> Error {
    ran(name, text).expect_err("refused")
}

/// What loading `text` as the script `scripts/refused.luau` gives: the component it declares, or
/// why it's refused. Its budget is a mod's, which loops of few turns pass.
fn ran(name: &str, text: &str) -> gg_core::Result<String> {
    let dir = Scratch::new(&format!("luau-refused-{name}"));
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let path = dir.0.join("scripts/refused.luau");
    fs::write(&path, text).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    host.host.borrow_mut().limit_budget();
    host.load(&mut cx, &path)
}

/// A script's relative path, and a folder's, is from the asset root, not the working directory.
#[test]
fn a_script_s_relative_path_is_from_the_asset_root() {
    let dir = Scratch::new("luau-relative");
    fs::create_dir_all(dir.0.join("scripts/more")).expect("a directory");
    fs::write(dir.0.join("scripts/spin.luau"), SPIN).expect("written");
    let still = "local Still = gg.declare(\"Still\", {})\nreturn Still\n";
    fs::write(dir.0.join("scripts/more/still.luau"), still).expect("written");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let mut host = Scripts::new().expect("Luau starts");
    let spin = host
        .load(&mut cx, "scripts/spin.luau")
        .expect("the script loads");
    assert_eq!(spin, "Spin");
    let more = host
        .load_folder(&mut cx, "scripts/more")
        .expect("the folder loads");
    assert_eq!(more, ["Still"]);
}

/// The default of field `name` of component type `component`.
fn default(world: &World, component: &str, name: &str) -> Option<Value> {
    match world.default_of(component).expect("a default") {
        Value::Struct(fields) => fields.into_iter().find(|(field, _)| field == name),
        _ => None,
    }
    .map(|(_, value)| value)
}

#[test]
fn a_script_runs_for_each_entity_with_its_component_reaching_rust_s_fields_and_its_own() {
    let dir = Scratch::new("luau-runs");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/spin.luau", SPIN)]);
    let world = cx.world_mut();
    let spun = world.spawn(Mover::new());
    let still = world.spawn(Mover::new());
    world.add_default(spun, "Spin").expect("added");
    let names: Vec<String> = match world.default_of("Spin").expect("a default") {
        Value::Struct(fields) => fields.into_iter().map(|(name, _)| name.into()).collect(),
        _ => Vec::new(),
    };
    assert_eq!(names, ["count", "on", "other", "rate", "toward"]);
    for _ in 0..4 {
        host.run(cx.world_mut());
    }
    let world = cx.world();
    let mover = world.get::<Mover>(spun).expect("a mover");
    let mut angle = 0.25f32;
    for _ in 0..4 {
        angle = (f64::from(angle) + 2.0 * Tick::DT.as_secs_f64()) as f32;
    }
    assert_eq!(mover.angle.to_bits(), angle.to_bits());
    assert_eq!(mover.steps, 4);
    assert!(mover.on);
    assert_eq!(mover.at, Vec3::new(4.0, 8.0, 12.0));
    assert_eq!(mover.turn, Quat::from_rotation_z(angle));
    assert_eq!(mover.target, Some(spun));
    let count = world.get_field(spun, "Spin", "count").expect("a count");
    assert_eq!(count, Value::F64(4.0));
    let other = world.get_field(spun, "Spin", "other").expect("an entity");
    assert_eq!(other, Value::Option(Some(Box::new(Value::Entity(spun)))));
    let untouched = world.get::<Mover>(still).expect("a mover");
    assert_eq!((untouched.angle, untouched.steps), (0.25, 0));
}

#[test]
fn a_script_that_fails_for_one_entity_runs_on_for_the_others() {
    let dir = Scratch::new("luau-fails");
    let script = "local Mover = gg.component(\"Mover\")\n\
            local Step = gg.declare(\"Step\", {})\n\
            function Step.tick(entity, dt)\n\
                entity[Mover.steps] = entity[Mover.steps] + 1\n\
            end\n\
            return Step\n";
    let (mut cx, mut host) = loaded(&dir, &[("scripts/step.luau", script)]);
    let world = cx.world_mut();
    let bare = world.spawn(());
    let mover = world.spawn(Mover::new());
    world.add_default(bare, "Step").expect("added");
    world.add_default(mover, "Step").expect("added");
    host.run(cx.world_mut());
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 2);
}

#[test]
fn scripts_go_without_what_would_run_otherwise_on_another_platform_or_in_another_run() {
    let dir = Scratch::new("luau-sandbox");
    let script = "return gg.declare(\"Gone\", {\n\
            stripped = os == nil and debug == nil and collectgarbage == nil and gcinfo == nil\n\
                and getfenv == nil and setfenv == nil and loadstring == nil and require ~= nil\n\
                and newproxy == nil,\n\
            random = math.random ~= nil and math.randomseed == nil and vector.angle == nil,\n\
            sin = math.sin(1.2345),\n\
            pow = math.pow(2, 0.5),\n\
            log = math.log(10, 3),\n\
        })\n";
    let (cx, _host) = loaded(&dir, &[("scripts/gone.luau", script)]);
    let world = cx.world();
    assert_eq!(default(world, "Gone", "stripped"), Some(Value::Bool(true)));
    assert_eq!(default(world, "Gone", "random"), Some(Value::Bool(true)));
    let sin = default(world, "Gone", "sin");
    assert_eq!(sin, Some(Value::F64(libm::sin(1.2345))));
    let pow = default(world, "Gone", "pow");
    assert_eq!(pow, Some(Value::F64(libm::pow(2.0, 0.5))));
    let log = default(world, "Gone", "log");
    assert_eq!(log, Some(Value::F64(libm::log(10.0) / libm::log(3.0))));
}

/// Library functions that make an integer of a number fail on one out of range or not finite.
///
/// Platforms cast such numbers differently. The functions fail called as functions or as methods.
/// `string.format`'s conversion fails the same way. In range, the functions work as Luau's own.
/// `table.insert`'s value may be any size.
#[test]
fn library_functions_refuse_numbers_that_platforms_make_other_integers_of() {
    let dir = Scratch::new("luau-integers");
    let script = "return gg.declare(\"Checked\", {\n\
            sub = string.sub(\"abcd\", 2, -2) == \"bc\" and (\"abcd\"):sub(3) == \"cd\",\n\
            band = bit32.band(1099511627781, 7),\n\
            format = string.format(\"%d %x %5.1f %s\", -3, 255, 2.3, 1e300)\n\
                == \"-3 ff   2.3 \" .. tostring(1e300),\n\
            insert = (function() local t = {} table.insert(t, 1e300) return t[1] end)(),\n\
            unpack = select(2, unpack({ 7, 8, 9 }, 1, 3)),\n\
            buffer = buffer.readu8(buffer.fromstring(\"\\5\"), 0),\n\
        })\n";
    let (cx, _host) = loaded(&dir, &[("scripts/checked.luau", script)]);
    let world = cx.world();
    let checked = |name| default(world, "Checked", name);
    assert_eq!(checked("sub"), Some(Value::Bool(true)));
    assert_eq!(checked("band"), Some(Value::F64(5.0)));
    assert_eq!(checked("format"), Some(Value::Bool(true)));
    assert_eq!(checked("insert"), Some(Value::F64(1e300)));
    assert_eq!(checked("unpack"), Some(Value::F64(8.0)));
    assert_eq!(checked("buffer"), Some(Value::F64(5.0)));
    for (name, call) in [
        ("sub", "string.sub(\"abc\", 1e10)"),
        ("method", "(\"abc\"):sub(0/0)"),
        ("char", "string.char(65, 1/0)"),
        ("band", "bit32.band(1, 1e19)"),
        ("insert", "table.insert({}, 1e10, 1)"),
        ("select", "select(-1e10, 1, 2)"),
        ("buffer", "buffer.readu8(buffer.create(1), 0/0)"),
        ("write", "buffer.writeu32(buffer.create(4), 0, 1e19)"),
        ("ldexp", "math.ldexp(1, 1e10)"),
        ("format-d", "string.format(\"%d\", 1e19)"),
        ("format-c", "string.format(\"%%%c\", -1e10)"),
        ("format-f", "string.format(\"%5.1f\", 0/0)"),
    ] {
        let text = format!("local _ = {call}\nreturn gg.declare(\"Refused\", {{}})");
        let message = refused(&format!("integer-{name}"), &text).to_string();
        let why = ["every platform casts it to", "C libraries write"];
        assert!(
            why.iter().any(|why| message.contains(why)),
            "{name}: {message}"
        );
    }
}

#[test]
fn a_script_that_sets_how_it_compiles_is_refused() {
    assert_eq!(
        refused("optimize", "--!optimize 2\nreturn 1").code(),
        "script.header"
    );
    let native = refused("native", "local x = 1\n--!native\nreturn 1");
    assert_eq!(native.code(), "script.header");
    assert!(
        native.to_string().starts_with("scripts/refused.luau:2: "),
        "{native}"
    );
    assert_eq!(
        refused("interpolated", "local s = `{2 --!native\n}`").code(),
        "script.header"
    );
    assert_eq!(
        refused("cr-optimize", "--\r--!optimize 2\nreturn 1").code(),
        "script.header"
    );
    assert_eq!(
        refused("cr-native", "--\r--!native\nreturn 1").code(),
        "script.header"
    );
    assert_eq!(
        refused("nul-optimize", "--\0--!optimize 2\nreturn 1").code(),
        "script.header"
    );
    assert_eq!(
        check("--\rrequire(\"./dep\")\n").expect("required after CR comment"),
        vec!["./dep".to_owned()]
    );
    let quoted = "--!strict\n-- a --!native in a comment\n--[==[ and\n--!native ]==]\n\
            local s = \"--!native\" .. '\\'--!native' .. [[--!native]]\n\
            local t = `--!native{\"}\"}--!native{ {1} }--!native`\n";
    check(quoted).expect("no header outside strings and comments");
}

#[test]
fn global_writes_to_method_names_and_native_attribute_cannot_bypass_disabled_builtins() {
    let text = "if false then sin = 1; band = 1; sub = 1; unpack = 1 end\n\
        @native\n\
        local function check_band()\n\
            return bit32.band(1e30)\n\
        end\n\
        local _ = check_band()\n\
        return gg.declare(\"Bypassed\", {})";
    let message = refused("disabled-builtin-bypass", text).to_string();
    assert!(
        message.contains("every platform casts it to"),
        "expected cast guard, got: {message}"
    );
    let dir = Scratch::new("luau-native-libm");
    let script = "if false then sin = 1; pow = 1 end\n\
        @native\n\
        local function trig()\n\
            return math.sin(1.2345)\n\
        end\n\
        return gg.declare(\"NativeLibm\", { sin = trig() })\n";
    let (cx, _host) = loaded(&dir, &[("scripts/native_libm.luau", script)]);
    assert_eq!(
        default(cx.world(), "NativeLibm", "sin"),
        Some(Value::F64(libm::sin(1.2345)))
    );
}

#[test]
fn a_script_that_doesn_t_declare_its_component_as_a_script_does_is_refused() {
    assert_eq!(refused("syntax", "local = 1").code(), "script.bad");
    assert_eq!(refused("none", "return {}").code(), "script.bad");
    let other = "local One = gg.declare(\"One\", {})\nreturn {}";
    assert_eq!(refused("other", other).code(), "script.bad");
    let twice = "gg.declare(\"One\", {})\nreturn gg.declare(\"Two\", {})";
    assert_eq!(refused("twice", twice).code(), "script.bad");
    let rust = "return gg.declare(\"Mover\", {})";
    assert_eq!(refused("rust", rust).code(), "reflect.name_taken");
    let tick = "return gg.declare(\"Ticked\", { tick = 1 })";
    assert_eq!(refused("tick", tick).code(), "script.bad");
    let unknown = "local Nope = gg.component(\"Nope\")\nreturn gg.declare(\"Fine\", {})";
    assert_eq!(refused("unknown", unknown).code(), "script.bad");
}

/// Steps a mover by its own field `by` (declared in `fields`) times `step`.
fn stepper(step: u32, fields: &str) -> String {
    format!(
        "local Mover = gg.component(\"Mover\")\n\
             local Step = gg.declare(\"Step\", {{ {fields} }})\n\
             function Step.tick(entity, dt)\n\
                 entity[Mover.steps] = entity[Mover.steps] + entity[Step.by] * {step}\n\
             end\n\
             return Step\n"
    )
}

/// Copies a stepper's `by` into its mover's speed, through a handle to another script's field.
const COPY: &str = "local Mover = gg.component(\"Mover\")\n\
        local Step = gg.component(\"Step\")\n\
        local Copy = gg.declare(\"Copy\", {})\n\
        function Copy.tick(entity, dt)\n\
            entity[Mover.speed] = entity[Step.by]\n\
        end\n\
        return Copy\n";

/// Reloads `scripts/step.luau` with `text`, as an edit does.
fn reload(cx: &mut Context, text: impl Into<String>) -> Result<Done> {
    let edit = Edit::Script {
        path: "scripts/step.luau".to_owned(),
        text: text.into(),
    };
    cx.apply_edit(edit)
}

#[test]
fn a_reload_runs_from_the_next_tick_its_components_keeping_the_fields_it_keeps() {
    let dir = Scratch::new("luau-reload");
    let first = stepper(1, "by = 1, on = true, gone = 3");
    let scripts = [("scripts/step.luau", &*first), ("scripts/copy.luau", COPY)];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    let mover = world.spawn(Mover::new());
    world.add_default(mover, "Step").expect("added");
    world.add_default(mover, "Copy").expect("added");
    let by = Value::F64(5.0);
    world.set_field(mover, "Step", "by", &by).expect("set");
    host.run(cx.world_mut());
    reload(&mut cx, stepper(10, "by = 1, on = true, gone = 3")).expect("reloaded");
    host.run(cx.world_mut());
    let steps = |cx: &Context| cx.world().get::<Mover>(mover).expect("a mover").steps;
    assert_eq!(steps(&cx), 55);
    // `gone` is dropped, `on` changed kind, and `ahead` is added. `by` now sorts second, where the
    // other script's handle must find it.
    let fields = "by = 2, on = 7, ahead = vector.create(1, 2, 3)";
    reload(&mut cx, stepper(100, fields)).expect("reloaded");
    let world = cx.world();
    let spun = world.get_field(mover, "Step", "").expect("a stepper");
    let expected = Value::Struct(vec![
        ("ahead".into(), Value::Vec3(Vec3::new(1.0, 2.0, 3.0))),
        ("by".into(), Value::F64(5.0)),
        ("on".into(), Value::F64(7.0)),
    ]);
    assert_eq!(spun, expected);
    assert_eq!(default(world, "Step", "by"), Some(Value::F64(2.0)));
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 555);
    let speed = cx.world().get::<Mover>(mover).expect("a mover").speed;
    assert_eq!(speed, 5.0);
    // Refused: a script that doesn't compile, one renaming its component, and one no layer
    // loaded. The script runs as before.
    let refused = |result: Result<Done>| result.expect_err("refused").code().to_string();
    assert_eq!(refused(reload(&mut cx, "local = ")), "script.bad");
    let renamed = stepper(1, "by = 1").replace("\"Step\"", "\"Stride\"");
    assert_eq!(refused(reload(&mut cx, renamed)), "script.renamed");
    let unknown = Edit::Script {
        path: "scripts/none.luau".to_owned(),
        text: COPY.to_owned(),
    };
    assert_eq!(refused(cx.apply_edit(unknown)), "script.unknown");
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 1055);
}

/// A folder's scripts load in the order of their paths, those in folders inside it too. Only files
/// ending in `.luau` are scripts. A folder not there holds none.
///
/// An edit adding a script inside the folder loads it, and one outside any is unknown. A world
/// from before the add, such as one restored, gets its type as the scripts next run.
#[test]
fn a_folder_s_scripts_load_and_one_added_loads_through_an_edit() {
    let dir = Scratch::new("luau-folder");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(scripts.join("sub")).expect("a directory");
    // `Copy` names `Step`, so it loads second: `step.luau` sorts before `sub/`.
    fs::write(scripts.join("step.luau"), stepper(1, "by = 1")).expect("written");
    fs::write(scripts.join("sub/copy.LUAU"), COPY).expect("written");
    fs::write(scripts.join("gg.d.luau"), "declare gg: any\n").expect("written");
    fs::write(scripts.join("abé1.d.luau"), "declare y: number\n").expect("written");
    fs::write(scripts.join("sub/types.D.LUAU"), "declare x: number\n").expect("written");
    fs::write(scripts.join("abé1.txt"), "multibyte boundary\n").expect("written");
    fs::write(scripts.join("notes.txt"), "not a script").expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    let declared = host.load_folder(&mut cx, &scripts).expect("loaded");
    assert_eq!(declared, ["Step", "Copy"]);
    let none = host.load_folder(&mut cx, dir.0.join("none"));
    assert_eq!(none.expect("none").len(), 0);

    let added = stepper(1, "by = 1").replace("\"Step\"", "\"Added\"");
    let add = |cx: &mut Context, path: &str| {
        let text = added.clone();
        cx.apply_edit(Edit::Script {
            path: path.to_owned(),
            text,
        })
    };
    add(&mut cx, "scripts/sub/added.luau").expect("added");
    assert!(cx.world().component_named("Added").is_some());
    for outside in ["other/added.luau", "scriptsold/added.luau"] {
        let unknown = add(&mut cx, outside).expect_err("outside the folder");
        assert_eq!(unknown.code(), "script.unknown", "{outside}");
    }

    let mut before = World::default();
    before.register::<Mover>().expect("described");
    let mover = before.spawn(Mover::new());
    host.run(&mut before);
    before
        .add_default(mover, "Added")
        .expect("its type declared");
    host.run(&mut before);
    assert_eq!(before.get::<Mover>(mover).expect("a mover").steps, 1);
}

/// A development build's watch loads a script added to a folder that loaded, as a save.
#[cfg(feature = "dev")]
#[test]
fn a_script_added_to_a_loaded_folder_loads_as_it_s_saved() {
    let dir = Scratch::new("luau-folder-watch");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::write(scripts.join("step.luau"), stepper(1, "by = 1")).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    host.load_folder(&mut cx, &scripts).expect("loaded");
    fs::create_dir_all(scripts.join("sub")).expect("a directory");
    fs::write(scripts.join("sub/copy.luau"), COPY).expect("written");
    let mut stack = crate::layer::Stack::default();
    look(&mut cx, &mut stack);
    assert!(cx.world().component_named("Copy").is_some());
    let applied = cx.script.hosts.applied();
    let paths: Vec<&str> = applied.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(paths, ["scripts/sub/copy.luau", "scripts/step.luau"]);
}

/// A reload that moves its type's fields reaches the handles every other VM holds, like its own.
///
/// Such VMs include another layer's and a mod's. Each handle finds its field where it is now, and a
/// handle to a field gone fails.
#[test]
fn a_reload_reaches_the_handles_other_vms_hold_of_its_fields() {
    let dir = Scratch::new("luau-reload-elsewhere");
    let first = stepper(1, "by = 1");
    let (mut cx, mut steps) = loaded(&dir, &[("scripts/step.luau", &first)]);
    let path = dir.0.join("scripts/copy.luau");
    fs::write(&path, COPY).expect("written");
    let mut copies = Scripts::new().expect("Luau starts");
    copies.load(&mut cx, &path).expect("the script loads");
    let world = cx.world_mut();
    let mover = world.spawn(Mover::new());
    world.add_default(mover, "Step").expect("added");
    world.add_default(mover, "Copy").expect("added");
    let by = Value::F64(5.0);
    world.set_field(mover, "Step", "by", &by).expect("set");
    let speed = |cx: &Context| cx.world().get::<Mover>(mover).expect("a mover").speed;
    // `after` sorts first, where `by` was, which holds an entity now.
    reload(&mut cx, stepper(1, "after = gg.entity, by = 2")).expect("reloaded");
    steps.run(cx.world_mut());
    copies.run(cx.world_mut());
    assert_eq!(speed(&cx), 5.0);
    reload(&mut cx, stepper(1, "after = gg.entity")).expect("reloaded");
    cx.world_mut()
        .get_mut::<Mover>(mover)
        .expect("a mover")
        .speed = 1.0;
    copies.run(cx.world_mut());
    assert_eq!(speed(&cx), 1.0, "its field gone");
}

/// A world from before a reload that changed fields holds them as they are now, held aside and once
/// `stop` brings it back. So do components an undo restores.
#[cfg(feature = "dev")]
#[test]
fn what_comes_back_from_before_a_reload_holds_its_fields_as_they_are_now() {
    let dir = Scratch::new("luau-stop");
    let first = stepper(1, "by = 1, gone = true");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/step.luau", &first)]);
    let world = cx.world_mut();
    let kept = world.spawn(Mover::new());
    let deleted = world.spawn(Mover::new());
    for entity in [kept, deleted] {
        world.add_default(entity, "Step").expect("added");
        let by = Value::F64(4.0);
        world.set_field(entity, "Step", "by", &by).expect("set");
    }
    let deleted = world.id(deleted).expect("alive");
    let mut log = crate::ecs::Log::default();
    let delete = crate::ecs::Operation::Delete { entity: deleted };
    log.apply_all(world, vec![delete]).expect("deleted");
    let mut stack = crate::layer::Stack::default();
    stack.play(&mut cx, 0);
    reload(&mut cx, stepper(1, "by = 1, ahead = true")).expect("reloaded");
    let expected = Value::Struct(vec![
        ("ahead".into(), Value::Bool(true)),
        ("by".into(), Value::F64(4.0)),
    ]);
    let step = |world: &World, entity| world.get_field(entity, "Step", "").expect("a stepper");
    // The world as edited holds the fields as the reload left them, so a snapshot holds them too.
    let edited = &cx.dev.edited.as_ref().expect("held aside").world;
    assert_eq!(step(edited, kept), expected, "the world as edited");
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(step(cx.world(), kept), expected);
    log.undo(cx.world_mut()).expect("undone");
    let world = cx.world();
    let back = world.entity(deleted).expect("back");
    assert_eq!(step(world, back), expected);
    host.run(cx.world_mut());
    let steps = cx.world().get::<Mover>(kept).expect("a mover").steps;
    assert_eq!(steps, 4);
}

/// Counts a mover's steps through a local, after a comment, so a breakpoint asked at the
/// comment's line takes the function's.
const COUNTED: &str = "local Mover = gg.component(\"Mover\")\n\
        local Step = gg.declare(\"Step\", { by = 1, forever = false })\n\
        \n\
        -- Counts.\n\
        function Step.tick(entity, dt)\n\
            local steps = entity[Mover.steps]\n\
            steps = steps + entity[Step.by]\n\
            entity[Mover.steps] = steps\n\
            while entity[Step.forever] do end\n\
        end\n\
        \n\
        return Step\n";

/// A context rooted at `dir` with two movers stepped by [`COUNTED`], debugged by `debugger`, and
/// its host.
#[cfg(feature = "dev")]
fn debugged(dir: &Scratch, debugger: &Arc<Debugger>) -> (Context, Scripts, [Entity; 2]) {
    let (mut cx, host) = loaded(dir, &[("scripts/step.luau", COUNTED)]);
    cx.script.hosts.debug(debugger.clone());
    let world = cx.world_mut();
    let movers = [(); 2].map(|()| world.spawn(Mover::new()));
    for mover in movers {
        world.add_default(mover, "Step").expect("added");
    }
    (cx, host, movers)
}

/// What a stop's frame holds in the local `name`.
#[cfg(feature = "dev")]
fn local(stop: &gg_api::Stop, name: &str) -> serde_json::Value {
    let locals = &stop.frames[0].locals;
    let found = locals.iter().find(|local| local.name == name);
    found.map_or(serde_json::Value::Null, |local| local.value.clone())
}

/// A script stops at a breakpoint in its tick and waits, with stack and locals, until told to go
/// on.
///
/// - Step over goes to the next line.
/// - Step out goes to the next entity's tick.
/// - Continue goes to the next stop.
///
/// The ticks then end as they would have.
#[cfg(feature = "dev")]
#[test]
fn a_script_stops_at_a_breakpoint_and_steps_over_and_out_until_it_goes_on() {
    use gg_api::{DebugAction, StopReason};
    let dir = Scratch::new("luau-breakpoint");
    let debugger = Arc::new(Debugger::default());
    let (mut cx, mut host, movers) = debugged(&dir, &debugger);
    let ids = movers.map(|mover| cx.world().id(mover).expect("alive").to_string());
    debugger.set("scripts/step.luau".to_owned(), vec![7]);
    cx.script.hosts.place();
    let client = debugger.clone();
    let client = std::thread::spawn(move || {
        let mut stops = Vec::new();
        let wait = std::time::Duration::from_secs(20);
        let actions = [
            DebugAction::StepOver,
            DebugAction::StepOut,
            DebugAction::Continue,
        ];
        for action in actions {
            stops.push(client.answer(wait).stopped.expect("a stop"));
            client.act(action).expect("it goes on");
        }
        stops.push(client.answer(wait).stopped.expect("a stop"));
        client.set("scripts/step.luau".to_owned(), Vec::new());
        client.act(DebugAction::Continue).expect("it goes on");
        stops
    });
    host.run(cx.world_mut());
    let stops = client.join().expect("the client didn't panic");
    let at = |stop: &gg_api::Stop| (stop.number, stop.why, stop.frames[0].line);
    let numbers: Vec<_> = stops.iter().map(at).collect();
    assert_eq!(
        numbers,
        [
            (1, StopReason::Breakpoint, 7),
            (2, StopReason::Step, 8),
            (3, StopReason::Step, 6),
            (4, StopReason::Breakpoint, 7),
        ]
    );
    let frame = &stops[0].frames[0];
    assert_eq!(
        (&*frame.script, &*frame.function),
        ("scripts/step.luau", "tick")
    );
    assert_eq!(local(&stops[0], "entity"), serde_json::json!(ids[0]));
    assert_eq!(
        local(&stops[0], "dt"),
        serde_json::json!(Tick::DT.as_secs_f64())
    );
    assert_eq!(local(&stops[0], "steps"), serde_json::json!(0.0));
    assert_eq!(local(&stops[1], "steps"), serde_json::json!(1.0));
    assert_eq!(local(&stops[2], "entity"), serde_json::json!(ids[1]));
    let upvalues = &stops[0].frames[0].upvalues;
    let names: Vec<&str> = upvalues.iter().map(|upvalue| &*upvalue.name).collect();
    assert_eq!(names, ["Mover", "Step"]);
    assert_eq!(upvalues[0].value, serde_json::json!("(table)"));
    let world = cx.world();
    for mover in movers {
        assert_eq!(world.get::<Mover>(mover).expect("a mover").steps, 1);
    }
    let after = debugger.answer(std::time::Duration::ZERO);
    assert_eq!((after.stopped, after.asked, after.stops), (None, None, 4));
    assert!(after.breakpoints.is_empty());
    assert!(
        cx.script.hosts.took_stop(),
        "the main loop learns of the stop"
    );
    let refused = debugger
        .act(DebugAction::Continue)
        .expect_err("nothing stopped");
    assert_eq!(refused.code(), "script.not_stopped");
}

/// A pause stops at the next line a script runs, its tick's first. An interrupt in a running call
/// finds a pause asked during that call.
#[cfg(feature = "dev")]
#[test]
fn a_pause_stops_the_next_line_a_script_runs() {
    use gg_api::{DebugAction, StopReason};
    let dir = Scratch::new("luau-pause");
    let debugger = Arc::new(Debugger::default());
    let (mut cx, mut host, movers) = debugged(&dir, &debugger);
    debugger.act(DebugAction::Pause).expect("asked");
    assert_eq!(
        debugger.answer(std::time::Duration::ZERO).asked,
        Some(DebugAction::Pause)
    );
    let client = debugger.clone();
    let client = std::thread::spawn(move || {
        let stop = client.answer(std::time::Duration::from_secs(20)).stopped;
        client.act(DebugAction::Continue).expect("it goes on");
        stop.expect("a stop")
    });
    host.run(cx.world_mut());
    let stop = client.join().expect("the client didn't panic");
    assert_eq!((stop.why, stop.frames[0].line), (StopReason::Pause, 6));
    let id = cx.world().id(movers[0]).expect("alive").to_string();
    assert_eq!(local(&stop, "entity"), serde_json::json!(id));
    assert_eq!(debugger.answer(std::time::Duration::ZERO).stops, 1);
    // Asked again, an interrupt in a running call finds it.
    debugger.act(DebugAction::Pause).expect("asked");
    let shared = &host.host.borrow().shared;
    let interrupt = lent(shared, cx.world_mut(), || interrupted(1));
    assert!(matches!(interrupt, Interrupt::Pause));
}

/// A breakpoint takes the next line with code from the line asked. It is kept for a script until
/// the script loads, and is placed again in the script's new functions on reload.
#[cfg(feature = "dev")]
#[test]
fn a_breakpoint_takes_the_next_line_with_code_and_follows_its_script_as_it_reloads() {
    let dir = Scratch::new("luau-placed");
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let debugger = Arc::new(Debugger::default());
    cx.script.hosts.debug(debugger.clone());
    debugger.set("scripts/step.luau".to_owned(), vec![12, 3, 9, 13]);
    let placed = |debugger: &Debugger| -> Vec<(u32, Option<u32>)> {
        let answer = debugger.answer(std::time::Duration::ZERO);
        let breakpoints = answer.breakpoints.iter();
        breakpoints.map(|at| (at.line, at.placed)).collect()
    };
    assert_eq!(
        placed(&debugger),
        [(3, None), (9, None), (12, None), (13, None)]
    );
    let path = dir.0.join("scripts/step.luau");
    fs::write(&path, COUNTED).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    host.load(&mut cx, &path).expect("the script loads");
    let scripts = debugger.answer(std::time::Duration::ZERO).scripts;
    assert_eq!(scripts, ["scripts/step.luau"]);
    // The comment's line takes the function's, set by the chunk.
    assert_eq!(
        placed(&debugger),
        [(3, Some(5)), (9, Some(9)), (12, Some(12)), (13, None)]
    );
    reload(&mut cx, format!("\n{COUNTED}")).expect("reloaded");
    assert_eq!(
        placed(&debugger),
        [(3, Some(3)), (9, Some(9)), (12, Some(13)), (13, Some(13))]
    );
}

/// Stepping works across coroutines: `StepOver` steps over `coroutine.resume`, `StepInto` steps
/// into the resumed coroutine, and `StepOut` inside a coroutine stops in its resumer when it yields
/// or returns.
#[cfg(feature = "dev")]
#[test]
fn stepping_tracks_coroutines_across_resume_and_yield() {
    use gg_api::{DebugAction, StopReason};

    let script = "local CoStep = gg.declare(\"CoStep\", { n = 0 })\n\
                  local function body()\n\
                      coroutine.yield(1)\n\
                      return 2\n\
                  end\n\
                  function CoStep.tick(entity, dt)\n\
                      local co = coroutine.create(body)\n\
                      local _, a = coroutine.resume(co)\n\
                      local _, b = coroutine.resume(co)\n\
                      entity[CoStep.n] = a + b\n\
                  end\n\
                  return CoStep\n";
    let dir = Scratch::new("luau-co-step");
    let debugger = Arc::new(Debugger::default());
    let (mut cx, mut host) = loaded(&dir, &[("scripts/co.luau", script)]);
    cx.script.hosts.debug(debugger.clone());
    let entity = cx.world_mut().spawn(());
    cx.world_mut().add_default(entity, "CoStep").expect("added");

    debugger.set("scripts/co.luau".to_owned(), vec![8]);
    cx.script.hosts.place();
    let client = debugger.clone();
    let client = std::thread::spawn(move || {
        let wait = std::time::Duration::from_secs(20);
        let mut lines = Vec::new();
        for action in [
            // At line 8 (`coroutine.resume(co)`): StepOver skips `body`'s yield and lands on line 9.
            DebugAction::StepOver,
            // At line 9 (`coroutine.resume(co)`): StepInto enters `body` at line 4 (`return 2`).
            DebugAction::StepInto,
            // At line 4 inside `co`: StepOut returns to resumer at line 10 (`entity[CoStep.n] = ...`).
            DebugAction::StepOut,
        ] {
            let stop = client.answer(wait).stopped.expect("a stop");
            lines.push((stop.why, stop.frames[0].line));
            if lines.len() == 1 {
                client.set("scripts/co.luau".to_owned(), Vec::new());
            }
            client.act(action).expect("it goes on");
        }
        let stop = client.answer(wait).stopped.expect("a stop");
        lines.push((stop.why, stop.frames[0].line));
        client.act(DebugAction::Continue).expect("it goes on");
        lines
    });
    host.run(cx.world_mut());
    let lines = client.join().expect("client didn't panic");
    assert_eq!(
        lines,
        [
            (StopReason::Breakpoint, 8),
            (StopReason::Step, 9),
            (StopReason::Step, 4),
            (StopReason::Step, 10),
        ]
    );
    assert_eq!(
        cx.world().get_field(entity, "CoStep", "n").expect("field"),
        Value::F64(3.0)
    );
}

/// A call into a script that never returns fails past its budget, saying where, and the game goes
/// on. For a tick, the others run. For a chunk, the call fails as the chunk loads.
#[test]
fn a_call_into_a_script_that_never_returns_fails_past_its_budget() {
    let dir = Scratch::new("luau-budget");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/step.luau", COUNTED)]);
    let world = cx.world_mut();
    let [stuck, free] = [(); 2].map(|()| world.spawn(Mover::new()));
    for mover in [stuck, free] {
        world.add_default(mover, "Step").expect("added");
    }
    let forever = Value::Bool(true);
    world
        .set_field(stuck, "Step", "forever", &forever)
        .expect("set");
    host.run(cx.world_mut());
    host.run(cx.world_mut());
    let steps = |mover| cx.world().get::<Mover>(mover).expect("a mover").steps;
    assert_eq!((steps(stuck), steps(free)), (2, 2));
    let never = refused(
        "never",
        "while true do end\nreturn gg.declare(\"Never\", {})",
    );
    assert_eq!(never.code(), "script.bad");
    let message = never.to_string();
    assert!(
        message.contains("scripts/refused.luau:1: the call into the script ran past its budget"),
        "{message}"
    );
    // A loop of many turns that ends runs.
    let looped = "local n = 0\nfor i = 1, 100000 do n += 1 end\n\
            return gg.declare(\"Looped\", { n = n })";
    let (cx, _host) = loaded(
        &Scratch::new("luau-budget-ends"),
        &[("scripts/l.luau", looped)],
    );
    assert_eq!(
        default(cx.world(), "Looped", "n"),
        Some(Value::F64(100_000.0))
    );
}

/// A call into a game's script has room for its world: a tick lists 100,000 entities, saves a list
/// of 100,000 values and loads it. A mod's tick of the same script runs past its budget.
///
/// Where a game's call had a mod's budget, it listed fewer than 50,000, and a save of more than
/// about 30,000 values never loaded.
#[test]
fn a_game_s_call_has_room_for_its_world() {
    let text = "local Crowd = gg.declare(\"Crowd\", { on = false })\n\
        function Crowd.tick(entity, dt)\n\
            if not entity[Crowd.on] then return end\n\
            local listed = gg.each(\"Crowd\")\n\
            gg.save(\"list\", table.create(99999, 1))\n\
            local loaded = gg.load(\"list\")\n\
            assert(#listed == 100000 and #loaded == 99999)\n\
            entity[Crowd.on] = false\n\
        end\n\
        return Crowd\n";
    let held = Held::new("crowd".to_owned(), Grant::all());
    for (held, fits) in [(None, true), (Some((held, 1 << 26)), false)] {
        let logged = crate::testing::logged();
        let mut host = Host::new(held).expect("Luau starts");
        let mut world = World::default();
        host.load(&mut world, "scripts/crowd.luau", text.to_owned())
            .expect("loads");
        let crowd: Vec<Entity> = (0..100_000).map(|_| world.spawn(())).collect();
        for &entity in &crowd {
            world.add_default(entity, "Crowd").expect("added");
        }
        // The first, so a mod's whole budget is left for it.
        (world.set_field(crowd[0], "Crowd", "on", &Value::Bool(true))).expect("set");
        host.run(&mut world);
        let on = world.get_field(crowd[0], "Crowd", "on").expect("a field");
        assert_eq!(on, Value::Bool(!fits), "fits: {fits}");
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes.is_empty(), fits, "{codes:?}");
    }
}

/// A call into a game's script that never ends still fails: a loop after a million turns, as soon
/// as a mod's would, whatever each turn costs, and a pattern that backtracks without end, which
/// turns no loop of Luau's, past the call's 64 million interrupts.
#[test]
fn a_game_s_call_that_never_ends_fails() {
    let mut host = Host::new(None).expect("Luau starts");
    let mut world = World::default();
    let mut failed = |text: &str| {
        let loaded = host.load(&mut world, "scripts/never.luau", text.to_owned());
        loaded.expect_err("past the budget").to_string()
    };
    let turns = "scripts/never.luau:2: the call into the script ran past its budget of 1000000 \
                 calls, returns and turns of a loop";
    for text in [
        "local x = 0\nwhile true do x += 1 end",
        // `pcall` catches the failure, and the next turn fails.
        "local function never() while true do end end\nwhile true do pcall(never) end",
        // Each turn's body costs 4 interrupts more.
        &format!("local x = 0\nwhile true do {} end", "x += 1 ".repeat(12)),
    ] {
        let message = failed(text);
        assert!(message.contains(turns), "{text}: {message}");
    }
    let pattern = "local a = string.rep(\"a\", 60)\nlocal f = a:find(\"a*a*a*a*a*a*a*a*a*a*b\")";
    let message = failed(pattern);
    let over = "scripts/never.luau:2: the call into the script ran past its budget of 64000000 of \
                Luau's interrupts";
    assert!(message.contains(over), "{message}");
}

/// No script code runs outside a call into a script, the only place a script's budget holds.
///
/// A chunk is checked against what it returns by identity, so its tables' `__eq` isn't called.
/// That `__eq` never returns. A script's function called outside any call fails at its first
/// interrupt.
#[test]
fn no_script_code_runs_outside_a_call_into_a_script() {
    let eq = "local mt = { __eq = function() while true do end end }\n\
            local X = setmetatable(gg.declare(\"X\", {}), mt)\n\
            return setmetatable({}, mt)\n";
    let eq = refused("eq", eq);
    assert_eq!(eq.code(), "script.bad");
    assert!(eq.to_string().contains("returns other than `X`"), "{eq}");
    let turns = "local Turns = gg.declare(\"Turns\", {})\n\
            function Turns.tick(entity, dt)\n\
                for i = 1, 2 do end\n\
            end\n\
            return Turns\n";
    let dir = Scratch::new("luau-outside");
    let (_cx, host) = loaded(&dir, &[("scripts/turns.luau", turns)]);
    let tick = host.host.borrow().scripts[0].tick.clone().expect("a tick");
    let outside = tick.call::<()>(()).expect_err("it has no budget");
    let message = outside.to_string();
    assert!(
        message.contains("scripts/turns.luau:3: script code ran outside a call into a script"),
        "{message}"
    );
}

/// A script's write is refused like `World::set_field` refuses it, with its code, and the field
/// stays as it was.
///
/// The refused writes are a number out of the field's bounds (a collider's density below 0, or
/// not finite), and `Parent`, which the world keeps.
#[test]
fn a_script_s_write_is_refused_as_a_field_set_by_name_is() {
    let dir = Scratch::new("luau-checked");
    let script = "local Box = gg.component(\"BoxCollider2D\")\n\
            local Dense = gg.declare(\"Dense\", { to = 1 })\n\
            function Dense.tick(entity, dt)\n\
                entity[Box.density] = entity[Dense.to]\n\
            end\n\
            return Dense\n";
    let (mut cx, mut host) = loaded(&dir, &[("scripts/dense.luau", script)]);
    let world = cx.world_mut();
    let dense = world.spawn(crate::BoxCollider2D::default());
    world.add_default(dense, "Dense").expect("added");
    let collider = world.component_named("BoxCollider2D").expect("registered");
    let mut fields = world.fields_of(collider).iter();
    let density = fields.position(|field| field.name == "density");
    let density = u32::try_from(density.expect("a density")).expect("few fields");
    for to in [-1.0, f64::NAN] {
        let world = cx.world_mut();
        world
            .set_field(dense, "Dense", "to", &Value::F64(to))
            .expect("set");
        host.run(world);
        let kept = world
            .get::<crate::BoxCollider2D>(dense)
            .expect("a collider");
        assert_eq!(kept.density, 1.0);
        let by_name = world.set_field(dense, "BoxCollider2D", "density", &Value::F32(to as f32));
        let scripted = set(
            world,
            (dense, collider, density),
            Field::F32,
            &Lua_::Number(to),
        );
        let codes = [scripted, by_name.map(drop)].map(|refused| refused.expect_err("refused"));
        assert_eq!(codes[0].code(), "reflect.out_of_range", "{:?}", codes[0]);
        assert_eq!(codes[0].code(), codes[1].code());
    }
    let world = cx.world_mut();
    let [parent, child] = [(); 2].map(|()| world.spawn(()));
    world.set_parent(child, Some(parent)).expect("parented");
    let id = world.component_named("Parent").expect("registered");
    let by_name = world.set_field(child, "Parent", "0", &Value::Entity(dense));
    let other = Lua_::LightUserData(handle(dense.to_bits()));
    let scripted = set(world, (child, id, 0), Field::Entity, &other);
    let codes = [scripted, by_name.map(drop)].map(|refused| refused.expect_err("refused"));
    assert_eq!(codes[0].code(), "reflect.read_only", "{:?}", codes[0]);
    assert_eq!(codes[0].code(), codes[1].code());
    assert_eq!(world.parent(child).expect("alive"), Some(parent));
}

/// A sand grid's cells read as `reflect.wrong_kind`, where the read panicked: scripts write them
/// as text, and read a grid's cells one at a time with `gg.sand`. The mod's run goes on.
#[test]
fn a_sand_grid_s_cells_read_as_an_error() {
    let mut world = World::default();
    world.register::<crate::Sand>().expect("described");
    let grid = world.spawn(crate::Sand::default());
    let grant = crate::grant::Grant::parse(["read:Sand"]).expect("capabilities");
    let held = Held::new("reader".to_owned(), grant);
    let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    let grid = handle(grid.to_bits());
    let cells = "local grid = ...\nreturn #grid[gg.component(\"Sand\").cells]";
    let read = called::<u32>(&mut host, &mut world, cells, grid);
    assert_eq!(code_of(&read), Some("reflect.wrong_kind"), "{read:?}");
    let width = "local grid = ...\nreturn grid[gg.component(\"Sand\").width]";
    let width: u32 = called(&mut host, &mut world, width, grid).expect("read");
    assert_eq!(width, 256);
}

#[test]
fn an_edit_reloading_a_script_reads_as_it_writes() {
    let edit = Edit::Script {
        path: "scripts/spin.luau".to_owned(),
        text: "return 1\n".to_owned(),
    };
    assert_eq!(Edit::from_value(&edit.to_value()).expect("an edit"), edit);
}

#[test]
fn a_declared_component_copies_hashes_and_saves_as_a_rust_one_does() {
    let dir = Scratch::new("luau-saved");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/spin.luau", SPIN)]);
    let world = cx.world_mut();
    let spun = world.spawn(Mover::new());
    world.add_default(spun, "Spin").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let copy = world.clone();
    assert_eq!(copy.hash(), world.hash());
    let whole = |world: &World| world.get_field(spun, "Spin", "").expect("a spin");
    assert_eq!(whole(&copy), whole(world));
    let mut changed = world.clone();
    let count = Value::F64(9.0);
    changed
        .set_field(spun, "Spin", "count", &count)
        .expect("set");
    assert_ne!(changed.hash(), world.hash());
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    changed
        .load_whole(text.lines().enumerate(), true)
        .expect("loads");
    assert_eq!(changed.hash(), world.hash());
    assert_eq!(whole(&changed), whole(world));
}

/// Declares `name` after `chunk`. Its tick runs `tick`, then sets its mover's steps to 7.
fn keeper(name: &str, chunk: &str, tick: &str) -> String {
    format!(
        "local Mover = gg.component(\"Mover\")\n{chunk}\n\
             local Kept = gg.declare(\"{name}\", {{}})\n\
             function Kept.tick(entity, dt)\n{tick}\nentity[Mover.steps] = 7\nend\n\
             return Kept\n"
    )
}

/// A chunk's `sequence`, which makes a counter: each call of the counter counts one more.
const SEQUENCE: &str = "local function sequence()\n\
        local n = 0\n\
        return function() n += 1 return n end\n\
    end";

/// A chunk keeps nothing that changes.
///
/// `script.state` refuses a function assigning a chunk local (directly or through another
/// function), a chunk keeping a function that assigns a local it holds (made by a function the
/// chunk called, kept in a table or not), or a chunk keeping a coroutine, buffer or `gmatch`
/// iterator, saying where. Once a chunk has run, its tables and globals are frozen, so a tick
/// writing them fails. The metatable entities share is frozen too. A function may assign its own
/// and its enclosing function's locals, and the chunk may keep a function that makes such a one.
#[test]
fn a_script_keeps_its_state_in_its_components() {
    let between = "local count = 0\n\
            local function add() return function() count += 1 end end";
    let maker = "local function maker()\n\
            local n = 0\n\
            return function() return function() n += 1 end end\n\
        end\n\
        local make = maker()";
    let factory = keeper(
        "K",
        &format!("{SEQUENCE}\nlocal next_wave = sequence()"),
        "entity[Mover.angle] = next_wave()",
    );
    let refusals = [
        (
            "assigned",
            keeper("K", "local count = 0", "count = count + 1"),
        ),
        ("between", keeper("K", between, "add()()")),
        ("factory", factory.clone()),
        (
            "kept-table",
            keeper(
                "K",
                &format!("{SEQUENCE}\nlocal waves = {{ next = sequence() }}"),
                "entity[Mover.angle] = waves.next()",
            ),
        ),
        ("maker", keeper("K", maker, "make()()")),
        (
            "iterator",
            keeper(
                "K",
                "local words = string.gmatch(\"a b c\", \"%a\")",
                "local _ = words()",
            ),
        ),
        (
            "coroutine",
            keeper(
                "K",
                "local co = coroutine.create(function() end)",
                "local _ = co",
            ),
        ),
        (
            "wrapped",
            keeper(
                "K",
                "local step = coroutine.wrap(function() end)",
                "local _ = step",
            ),
        ),
        ("buffer", keeper("K", "Bytes = buffer.create(4)", "")),
    ];
    for (name, text) in refusals {
        let refused = refused(name, &text);
        assert_eq!(refused.code(), "script.state", "{name}: {refused}");
    }
    let assigned = refused("line", &keeper("K", "local count = 0", "count = count + 1"));
    let message = assigned.to_string();
    assert!(
        message.starts_with("scripts/refused.luau:5: a function assigns `count`"),
        "{message}"
    );
    let message = refused("factory-line", &factory).to_string();
    assert!(
        message.starts_with("scripts/refused.luau:4: a function assigns `n`"),
        "{message}"
    );
    let hijack = "getmetatable(gg.entity).__tostring = nil\nreturn gg.declare(\"H\", {})";
    let hijack = refused("hijack", hijack);
    assert!(hijack.to_string().contains("readonly"), "{hijack}");
    let dir = Scratch::new("luau-state");
    let own = keeper(
        "Own",
        "local cache = { n = 0 }",
        "local n = 0\nlocal function more() n += 1 end\nmore()\nentity[Mover.angle] = n",
    );
    let table = keeper("Table", "local cache = { n = 0 }", "cache.n = 1");
    let global = keeper("Global", "Total = 0", "Total = 1");
    // A counter made in the tick counts within that call only.
    let fresh = keeper(
        "Fresh",
        SEQUENCE,
        "local next = sequence()\nnext()\nentity[Mover.angle] = next()",
    );
    // A kept function that only reads what its maker assigned.
    let reads = keeper(
        "Reads",
        "local function made()\nlocal n = 1\nlocal f = function() return n end\nn = 3\n\
             return f\nend\nlocal three = made()",
        "entity[Mover.angle] = three()",
    );
    let scripts = [
        ("scripts/own.luau", &*own),
        ("scripts/table.luau", &*table),
        ("scripts/global.luau", &*global),
        ("scripts/fresh.luau", &*fresh),
        ("scripts/reads.luau", &*reads),
    ];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    let movers = ["Own", "Table", "Global", "Fresh", "Reads"].map(|component| {
        let mover = world.spawn(Mover::new());
        world.add_default(mover, component).expect("added");
        mover
    });
    for _ in 0..2 {
        host.run(cx.world_mut());
    }
    let mover = |mover| cx.world().get::<Mover>(mover).expect("a mover");
    let steps = movers.map(|at| mover(at).steps);
    assert_eq!(steps, [7, 0, 0, 7, 7]);
    let angles = movers.map(|at| mover(at).angle);
    assert_eq!(angles, [1.0, 0.25, 0.25, 2.0, 3.0]);
}

/// A chunk that keeps a counter a module's function made is refused, naming the module's line.
#[test]
fn a_script_keeps_no_state_a_module_s_function_made() {
    let dir = Scratch::new("luau-state-module");
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    let sequence = "return { make = function()\nlocal n = 0\n\
            return function() n += 1 return n end\nend }\n";
    fs::write(dir.0.join("scripts/sequence.luau"), sequence).expect("written");
    let text = keeper(
        "Waves",
        "local next_wave = require(\"./sequence\").make()",
        "entity[Mover.angle] = next_wave()",
    );
    fs::write(dir.0.join("scripts/waves.luau"), text).expect("written");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let mut host = Scripts::new().expect("Luau starts");
    let refused = (host.load(&mut cx, "scripts/waves.luau")).expect_err("refused");
    assert_eq!(refused.code(), "script.state", "{refused}");
    let message = refused.to_string();
    assert!(
        message.starts_with("scripts/sequence.luau:3: a function assigns `n`"),
        "{message}"
    );
}

/// A component riding on another is given to each entity with that one, at its defaults, as the
/// scripts run, before its tick.
#[test]
fn a_component_riding_on_another_is_given_to_each_entity_with_it() {
    let dir = Scratch::new("luau-on");
    let rider = "local Mover = gg.component(\"Mover\")\n\
            local Rider = gg.declare(\"Rider\", { by = 3 }, { on = \"Mover\" })\n\
            function Rider.tick(entity, dt)\n\
                entity[Mover.steps] = entity[Mover.steps] + entity[Rider.by]\n\
            end\n\
            return Rider\n";
    let (mut cx, mut host) = loaded(&dir, &[("scripts/rider.luau", rider)]);
    let world = cx.world_mut();
    let [first, bare] = [world.spawn(Mover::new()), world.spawn(())];
    host.run(cx.world_mut());
    let later = cx.world_mut().spawn(Mover::new());
    host.run(cx.world_mut());
    let world = cx.world();
    let steps = |mover| world.get::<Mover>(mover).expect("a mover").steps;
    assert_eq!((steps(first), steps(later)), (6, 3));
    let by = world.get_field(later, "Rider", "by").expect("its own");
    assert_eq!(by, Value::F64(3.0));
    assert!(world.get_field(bare, "Rider", "by").is_err());
    for (name, options) in [
        ("on-unknown", "{ on = \"Nope\" }"),
        ("on-itself", "{ on = \"Riding\" }"),
        ("on-other", "{ under = \"Mover\" }"),
    ] {
        let text = format!("return gg.declare(\"Riding\", {{}}, {options})");
        assert_eq!(refused(name, &text).code(), "script.bad", "{name}");
    }
}

/// A string pattern that backtracks without end fails past its call's budget, when Luau's matcher
/// reaches the interrupt.
#[test]
fn a_pattern_that_backtracks_fails_past_its_budget() {
    let text = "local a = string.rep(\"a\", 40)\n\
            local found = string.find(a, \"a*a*a*a*a*a*a*a*b\")\n\
            return gg.declare(\"Matched\", {})";
    let error = refused("pattern", text);
    assert!(error.to_string().contains("ran past its budget"), "{error}");
}

/// A library call pays for its work by its arguments' sizes, so a loop of calls on long strings,
/// buffers or tables fails past its budget, as one that never ends does.
///
/// Each case's second line holds the call that runs past the budget, which the error names. Each
/// loads in a fraction of a second where calls cost one interrupt at any size.
#[test]
fn library_calls_pay_for_their_work_by_its_size() {
    check_call_budgets("charged", &CHARGED);
}

/// Each script must fail on its second line, where it makes the calls under test.
fn check_call_budgets(group: &str, cases: &[(&str, &str)]) {
    let mut loaded = Vec::new();
    for &(name, chunk) in cases {
        let text = format!("{chunk}\nreturn gg.declare(\"Refused\", {{}})");
        let message = match ran(&format!("{group}-{name}"), &text) {
            Ok(_) => {
                loaded.push(name);
                continue;
            }
            Err(error) => error.to_string(),
        };
        assert!(
            message
                .contains("scripts/refused.luau:2: the call into the script ran past its budget"),
            "{name}: {message}"
        );
    }
    assert!(
        loaded.is_empty(),
        "these load, where their calls should run past the budget: {loaded:?}"
    );
}

/// Chunks whose second line's library calls run past a budget, by name
/// ([`library_calls_pay_for_their_work_by_its_size`]).
///
/// - Variadic calls pay for the values they're given, here `...` given again in a loop.
/// - A `string.gsub` whose replacement calls a pattern that fails, caught, still pays for its own
///   matching.
/// - A plain find and a split are linear, so their loops run past the budget only by their bytes:
///   8 MiB here, and 64 MiB for a byte, which a find seeks as `memchr` does.
/// - A find reads its whole pattern to tell whether it's plain, and a match scans a set for its
///   end, even on an empty text. Each pays for those bytes, and for what it counted before it found
///   the pattern malformed: a long set's scan, and a short one's, which counts fewer steps than a
///   batch pays for.
/// - A back-reference to an empty capture moves along no text, but counts as an item each time.
/// - An unpack that fails pays for the data from its start, so a loop catching failures runs out.
/// - `X` packs nothing and reads no argument, so the `z` after it copies the first value.
const CHARGED: [(&str, &str); 57] = [
    (
        "select",
        "local t = table.create(20000, 1)\nlocal function f(...) \
         for i = 1, 100 do local n = select(\"#\", ...) end end f(unpack(t))",
    ),
    (
        "string.char",
        "local t = table.create(100000, 65)\nlocal function f(...) \
         for i = 1, 20 do local s = string.char(...) end end f(unpack(t))",
    ),
    (
        "utf8.char",
        "local t = table.create(100000, 65)\nlocal function f(...) \
         for i = 1, 20 do local s = utf8.char(...) end end f(unpack(t))",
    ),
    (
        "bit32.band",
        "local t = table.create(100000, 1)\nlocal function f(...) \
         for i = 1, 20 do local n = bit32.band(...) end end f(unpack(t))",
    ),
    (
        "table.pack",
        "local t = table.create(100000, 1)\nlocal function f(...) \
         for i = 1, 20 do local p = table.pack(...) end end f(unpack(t))",
    ),
    (
        "nested find",
        "local s = \"()\" .. string.rep(\"(\", 20000)\nlocal t = s:gsub(\"%b()\", function() \
         pcall(string.find, \"x\", \"[\") return \"\" end)",
    ),
    (
        "nested gmatch",
        "local s = \"()\" .. string.rep(\"(\", 20000)\nlocal t = s:gsub(\"%b()\", function() \
         pcall(string.gmatch(\"x\", \"[\")) return \"\" end)",
    ),
    (
        "nested coroutine",
        "local s = \"()\" .. string.rep(\"(\", 20000)\nlocal t = s:gsub(\"%b()\", function() \
         coroutine.resume(coroutine.create(function() string.find(\"x\", \"[\") end)) \
         return \"\" end)",
    ),
    (
        "fill",
        "local b = buffer.create(16777216)\n\
             for i = 1, 64 do buffer.fill(b, 0, 7) end",
    ),
    (
        "sort",
        "local t = table.create(200000, 1)\nfor i = 1, 10 do table.sort(t) end",
    ),
    ("move", "local _ = 0\ntable.move({}, 1, 8388608, 1, {})"),
    (
        "plain",
        "local s, p = string.rep(\"a\", 1048576), string.rep(\"a\", 1023) .. \"b\"\n\
             for i = 1, 8 do local found = s:find(p, 1, true) end",
    ),
    (
        "plain byte",
        "local s = string.rep(\"a\", 4194304)\n\
             for i = 1, 64 do local found = s:find(\"b\", 1, true) end",
    ),
    (
        "balanced",
        "local s = string.rep(\"(\", 20000)\nlocal found = s:find(\"%b()\")",
    ),
    (
        "chain",
        "local s, p = string.rep(\"a\", 16384), string.rep(\"a\", 1024) .. \".b\"\n\
             local found = s:find(p)",
    ),
    (
        "long pattern",
        "local p = string.rep(\"a\", 1048576)\nfor i = 1, 8 do local found = (\"\"):find(p) end",
    ),
    (
        "long set",
        "local p = \"[\" .. string.rep(\"a\", 1048576) .. \"]\"\n\
             for i = 1, 8 do local matched = (\"\"):match(p) end",
    ),
    (
        "gmatch again",
        "local f = (\"\"):gmatch(\"[\" .. string.rep(\"a\", 1048576) .. \"]\")\n\
             for i = 1, 8 do f() end",
    ),
    (
        "malformed",
        "local p = \"[\" .. string.rep(\"a\", 65536)\n\
             for i = 1, 32 do pcall(string.match, \"\", p) end",
    ),
    (
        "malformed, short",
        "local p = \"[\" .. string.rep(\"a\", 300)\n\
             for i = 1, 10000 do pcall(string.match, \"\", p) end",
    ),
    (
        "back-references",
        "local p = \"(a*)\" .. string.rep(\"%1\", 1000000)\n\
             for i = 1, 4 do local m = (\"x\"):match(p) end",
    ),
    (
        "back-references, gsub",
        "local p = \"(a*)\" .. string.rep(\"%1\", 1000000)\n\
             for i = 1, 4 do local t = (\"x\"):gsub(p, \"\") end",
    ),
    (
        "back-references, gmatch",
        "local p = \"(a*)\" .. string.rep(\"%1\", 1000000)\n\
             for i = 1, 4 do for m in (\"x\"):gmatch(p) do end end",
    ),
    (
        "replacement",
        "local s, r = string.rep(\"a\", 4096), string.rep(\"%0\", 2048)\n\
             local replaced = s:gsub(\"\", r)",
    ),
    (
        "match",
        "local s = string.rep(\"a\", 2097152)\nlocal matched = s:match(\"^a*$\")",
    ),
    (
        "gmatch",
        "local s = string.rep(\"a\", 20000)\nfor a in s:gmatch(\"a*b\") do end",
    ),
    (
        "split",
        "local s, p = string.rep(\"a\", 1048576), string.rep(\"a\", 255) .. \"b\"\n\
             for i = 1, 8 do local parts = s:split(p) end",
    ),
    ("rep", "local _ = 0\nlocal s = string.rep(\"x\", 33554432)"),
    (
        "sub",
        "local s = string.rep(\"x\", 8388608)\nfor i = 1, 4 do local t = s:sub(2) end",
    ),
    (
        "lower",
        "local s = string.rep(\"X\", 1048576)\nfor i = 1, 4 do local t = s:lower() end",
    ),
    (
        "utf8.len",
        "local s = string.rep(\"x\", 4194304)\nfor i = 1, 16 do local n = utf8.len(s) end",
    ),
    (
        "offset",
        "local s = \"a\" .. string.rep(\"\\x80\", 4194304)\nlocal at = utf8.offset(s, 2)",
    ),
    (
        "codes",
        "local s = string.rep(\"\\x80\", 8388608)\nlocal f = utf8.codes(s) f(s, 1)",
    ),
    (
        "byte",
        "local s = string.rep(\"x\", 500000)\nfor i = 1, 4 do local b = s:byte(1, -1) end",
    ),
    (
        "codepoint",
        "local s = string.rep(\"x\", 500000)\n\
             for i = 1, 4 do local c = utf8.codepoint(s, 1, -1) end",
    ),
    (
        "format",
        "local t = table.create(250, 1e300)\n\
             local s = string.format(string.rep(\"%f\", 250), unpack(t))",
    ),
    (
        "format-tostring",
        "local s = string.rep(\"x\", 1048576) \
         local t = setmetatable({}, { __tostring = function() return s end }) \
         local args = table.create(32, t)\n\
         local out = string.format(string.rep(\"%*\", 32), unpack(args))",
    ),
    (
        "sub-global-write",
        "if false then sub = 1 end local s = string.rep(\"x\", 4194304)\n\
         for i = 1, 8 do local r = string.sub(s, 1, 4194304) end",
    ),
    (
        "pack",
        "local _ = 0\nlocal s = string.pack(\"c2000000\", \"\")",
    ),
    (
        "packsize",
        "local f = string.rep(\" \", 2097152)\nlocal n = string.packsize(f)",
    ),
    (
        "unpack-string",
        "local f = string.rep(\" \", 1048576)\nlocal n = string.unpack(f, \"\")",
    ),
    (
        "unpack-caught",
        "local s = string.rep(\"x\", 1048576)\nfor i = 1, 64 do pcall(string.unpack, \"z\", s) end",
    ),
    (
        "pack after X",
        "local s = string.rep(\"x\", 1048576)\n\
             for i = 1, 64 do local p = string.pack(\"Xi4z\", s) end",
    ),
    (
        "concat",
        "local t = table.create(100000, 1.5)\nlocal s = table.concat(t, \",\")",
    ),
    (
        "concat-strings",
        "local t = table.create(32, string.rep(\"x\", 1048576))\nlocal s = table.concat(t)",
    ),
    (
        "unpack",
        "local t = table.create(500000, 1)\nfor i = 1, 4 do local x = unpack(t) end",
    ),
    (
        "insert",
        "local t = table.create(500000, 1)\nfor i = 1, 4 do table.insert(t, 1, 0) end",
    ),
    (
        "remove",
        "local t = table.create(500000, 1)\nfor i = 1, 4 do table.remove(t, 1) end",
    ),
    ("create", "local _ = 0\nlocal t = table.create(4194304)"),
    (
        "foreachi",
        "local t = table.create(200000, 1)\ntable.foreachi(t, function() end)",
    ),
    (
        "find",
        "local t = table.create(500000, 1)\nfor i = 1, 4 do local at = table.find(t, 2) end",
    ),
    (
        "strings",
        "local p, t = string.rep(\"x\", 4096), {}\n\
             for i = 1, 2000 do t[i] = p .. i end for i = 1, 4 do table.sort(t) end",
    ),
    (
        "copy",
        "local a, b = buffer.create(16777216), buffer.create(16777216)\n\
             for i = 1, 8 do buffer.copy(b, 0, a) end",
    ),
    (
        "writestring",
        "local s, b = string.rep(\"x\", 4194304), buffer.create(4194304)\n\
             for i = 1, 16 do buffer.writestring(b, 0, s) end",
    ),
    (
        "readstring",
        "local b = buffer.create(16777216)\nlocal s = buffer.readstring(b, 0, 16777216)",
    ),
    (
        "tostring",
        "local b = buffer.create(16777216)\nlocal s = buffer.tostring(b)",
    ),
    (
        "fromstring",
        "local s = string.rep(\"x\", 8388608)\n\
             for i = 1, 4 do local b = buffer.fromstring(s) end",
    ),
];

/// What scripts usually ask of the libraries fits a budget many times over, and the libraries
/// answer as Luau's own: `table.find`, `string.find`, `string.match`, `utf8.offset`, a
/// `string.gmatch` iterator and a `utf8.codes` iterator, which the engine's replace, included.
///
/// A replacement function's loop costs an interrupt a turn, and its call a few more, though its
/// `%b` scans the text once. Zero is one digit to `string.format`, so formatting zeros for a list
/// costs little.
#[test]
fn what_scripts_usually_ask_of_the_libraries_fits_the_budget() {
    let dir = Scratch::new("luau-usual");
    let script = "local t = {}\n\
        for i = 1, 1000 do t[i] = (i * 7919) % 1000 end\n\
        table.sort(t)\n\
        local names = {}\n\
        for name in string.gmatch(\"dig, fill,  paint\", \"[^,%s]+\") do\n\
            table.insert(names, name)\n\
        end\n\
        local codes = 0\n\
        for at, code in utf8.codes(\"h\\u{e9}llo\") do codes += code end\n\
        local long = \"()\" .. string.rep(\"x\", 80000)\n\
        local replaced = long:gsub(\"^%b()\", function()\n\
            local turns = 0\n\
            for i = 1, 500 do turns += 1 end\n\
            return `[{turns}]`\n\
        end)\n\
        local found = { 1, 2, 3, 2 }\n\
        local zeros = \"\"\n\
        for i = 1, 400 do zeros = string.format(\"%.1f %e %g\", 0, 0, -0.0) end\n\
        local key, value = (\"speed = 12\"):match(\"^(%a+)%s*=%s*(%d+)$\")\n\
        return gg.declare(\"Usual\", {\n\
            sorted = t[1] == 0 and t[1000] == 999,\n\
            names = table.concat(names, \"+\"),\n\
            codes = codes,\n\
            replaced = replaced:sub(1, 6),\n\
            formatted = string.format(\"%.2f %d %s\", 1.5, 7, \"x\"),\n\
            zeros = zeros,\n\
            found = table.find(found, 2) == 2 and table.find(found, 2, 3) == 4\n\
                and table.find(found, 5) == nil and table.find({}, nil) == nil,\n\
            outside = pcall(table.find, found, 2, 0) == false,\n\
            length = utf8.len(\"h\\u{e9}llo\"),\n\
            packed = string.unpack(\"i4\", string.pack(\"i4\", 7)),\n\
            searched = `{key}:{value} {(\"a.b\"):find(\".\", 1, true)} {(\"ab\"):match(\"\")}|`\n\
                .. `{(\"abc\"):match(\"b\")} {(\"abc\"):match(\"(b)(c)\")}`\n\
                .. ` {(\"abc\"):match(\"()c\")} {(\"abc\"):match(\"x\")}`\n\
                .. ` {(\"h\\u{e9}llo\"):find(\"l+\")} {utf8.offset(\"h\\u{e9}llo\", 3)}`,\n\
        })\n";
    let (cx, _host) = loaded(&dir, &[("scripts/usual.luau", script)]);
    let world = cx.world();
    let usual = |name| default(world, "Usual", name);
    assert_eq!(usual("sorted"), Some(Value::Bool(true)));
    assert_eq!(usual("names"), Some(Value::String("dig+fill+paint".into())));
    let codes = ['h', 'é', 'l', 'l', 'o'].map(u32::from).iter().sum::<u32>();
    assert_eq!(usual("codes"), Some(Value::F64(f64::from(codes))));
    assert_eq!(usual("replaced"), Some(Value::String("[500]x".into())));
    assert_eq!(usual("formatted"), Some(Value::String("1.50 7 x".into())));
    let zeros = "0.0 0.000000e+00 -0";
    assert_eq!(usual("zeros"), Some(Value::String(zeros.into())));
    let searched = "speed:12 2 |b b 3 nil 4 4";
    assert_eq!(usual("searched"), Some(Value::String(searched.into())));
    assert_eq!(usual("found"), Some(Value::Bool(true)));
    assert_eq!(usual("outside"), Some(Value::Bool(true)));
    assert_eq!(usual("length"), Some(Value::F64(5.0)));
    assert_eq!(usual("packed"), Some(Value::F64(7.0)));
}

/// Searches that go on from where the last match ended pay for each byte about once. So a loop of
/// them over a text of 64 KB fits a budget: plain finds, patterns anchored at each place,
/// `string.match` from a place, a `string.gmatch` loop, `utf8.offset` stepping, and
/// `string.unpack` reading on from where it stopped.
///
/// Where each search paid for the rest of the text, each loop but `string.gmatch`'s ran past its
/// budget. Where `string.unpack` paid for all its data, its loop did.
#[test]
fn searches_that_go_on_from_their_last_match_pay_for_each_byte_about_once() {
    let dir = Scratch::new("luau-scanning");
    let loops = [
        (
            "Split",
            "local pos, n = 1, 0\n\
             while true do\n\
                 local at = s:find(\",\", pos, true)\n\
                 if not at then break end\n\
                 n += 1\n\
                 pos = at + 1\n\
             end",
            13_107.0,
        ),
        (
            "Lex",
            "local pos, n = 1, 0\n\
             while pos <= #s do\n\
                 local a, b = s:find(\"^%a+\", pos)\n\
                 if a then n += 1 pos = b + 1 else pos += 1 end\n\
             end",
            13_107.0,
        ),
        (
            "Words",
            "local pos, n = 1, 0\n\
             while true do\n\
                 local word = s:match(\"%a+\", pos)\n\
                 if not word then break end\n\
                 n += 1\n\
                 pos += #word + 1\n\
             end",
            13_107.0,
        ),
        (
            "Gmatch",
            "local n = 0\nfor word in s:gmatch(\"%a+\") do n += 1 end",
            13_107.0,
        ),
        (
            "Offset",
            "local at, n = 1, 0\n\
             while at do\n\
                 at = utf8.offset(s, 2, at)\n\
                 n += 1\n\
             end",
            65_536.0,
        ),
        (
            "Unpack",
            "local pos, n = 1, 0\n\
             while pos + 3 <= #s do\n\
                 local v\n\
                 v, pos = string.unpack(\"<I4\", s, pos)\n\
                 n += 1\n\
             end",
            16_383.0,
        ),
    ];
    let texts: Vec<(String, String)> = (loops.iter())
        .map(|(name, body, _)| {
            let text = format!(
                "local s = string.rep(\"abcd,\", 13107)\n{body}\n\
                 return gg.declare(\"{name}\", {{ n = n }})\n"
            );
            (format!("scripts/{}.luau", name.to_lowercase()), text)
        })
        .collect();
    let scripts: Vec<(&str, &str)> = (texts.iter())
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let (cx, _host) = loaded(&dir, &scripts);
    for (name, _, n) in loops {
        assert_eq!(
            default(cx.world(), name, "n"),
            Some(Value::F64(n)),
            "{name}"
        );
    }
}

/// Calls that do little fit one budget, whatever the size of what they're given, beside the
/// attacks that still run past it ([`library_calls_pay_for_their_work_by_its_size`]). Each pays
/// for its work as it goes:
///
/// - a plain find in 4 MiB whose match is at its first byte, and one of a byte that isn't there;
/// - a `string.gsub` of a 50-byte replacement over 20 KB that matches nothing;
/// - `%b` over 4 KB: of calls, its parentheses balanced, and of text that has none;
/// - `table.sort` of 20,000 numbers;
/// - the first 100 lines of 512 KB by `string.gmatch`, as a search that stops early;
/// - `utf8.offset` one character on, from the start of 8 MiB;
/// - a split of 64 KB by a separator of 1 KB;
/// - `gg.fits` of sides past the 64 tiles a footprint covers, which pays for those 64;
/// - `table.sort` of strings, as Luau's sort ran each in a fraction of a budget: 1,000 short names
///   and one 64 KiB string; 2,000 and 5,000 descriptions of 64 to 4,096 bytes, and 8,000 of 32 to
///   2,048, which differ early; 2,000 drawn from 10 texts of 4 KiB, most alike; and three sorts of
///   2,000 strings of 400 bytes, which share all but their last few;
/// - a sort of a list that mixes strings, all alike, with a number, which fails in its first pass.
///
/// Where these paid their worst first, or a replacement at each place tried, each ran past its
/// budget: the split where it paid for its separator at each place. Where `gg.fits` paid for its
/// sides unclamped, it did too, and the sorts where they paid for their longest string at each
/// comparison. Where Luau sorted strings with the engine's comparison, the descriptions of 5,000
/// and 8,000 ran past it. Where a comparison compared a string alike to itself byte by byte, the
/// 8,000 texts and the mixed list did.
#[test]
fn calls_that_do_little_fit_a_budget_whatever_they_re_given() {
    let dir = Scratch::new("luau-fair");
    let fair = [
        (
            "Plain",
            "local s = \"x\" .. string.rep(\"a\", 4194304)\n\
             local n = s:find(\"x\", 1, true) + s:find(\"xa\", 1, true)\n\
                 + (s:find(\"b\", 1, true) or 0)",
            2.0,
        ),
        (
            "Replaced",
            "local s, r = string.rep(\"a\", 20000), string.rep(\"x\", 50)\n\
             local t, n = s:gsub(\"b\", r)\n\
             n += #t",
            20_000.0,
        ),
        (
            "Balanced",
            "local s = string.rep(\"f(x, (y + 1)) \", 300)\n\
             local n = 0\n\
             for call in s:gmatch(\"%b()\") do n += 1 end\n\
             if string.rep(\"x\", 4096):find(\"%b()\") then n = -1 end",
            300.0,
        ),
        (
            "Sorted",
            "local t = {}\n\
             for i = 1, 20000 do t[i] = (i * 7919) % 20000 end\n\
             table.sort(t)\n\
             local n = t[1] + t[20000]",
            19_999.0,
        ),
        (
            "Lines",
            "local s = string.rep(string.rep(\"x\", 79) .. \"\\n\", 6554)\n\
             local n = 0\n\
             for line in s:gmatch(\"[^\\n]+\") do\n\
                 n += 1\n\
                 if n == 100 then break end\n\
             end",
            100.0,
        ),
        (
            "Stepped",
            "local s = string.rep(\"\\u{e9}\", 4194304)\n\
             local n = utf8.offset(s, 2) + utf8.offset(s, 3)",
            8.0,
        ),
        (
            "Split",
            "local s, p = string.rep(\"ab\", 32768), string.rep(\"-\", 1024)\n\
             local n = #s:split(p) + #(s .. p .. s):split(p)",
            3.0,
        ),
        (
            "Fitted",
            "local n = 0\n\
             for i = 1, 50 do\n\
                 if pcall(gg.fits, vector.create(0, 0, 0), 1000, 1000) then n += 1 end\n\
             end",
            50.0,
        ),
        (
            "Named",
            "local t = {}\n\
             for i = 1, 1000 do t[i] = \"name\" .. (i * 7919) % 1000 end\n\
             t[1001] = string.rep(\"z\", 65536)\n\
             table.sort(t)\n\
             local n = if t[1] == \"name0\" and #t[1001] == 65536 then #t else 0",
            1001.0,
        ),
        (
            "Repeated",
            "local texts, t = {}, {}\n\
             for k = 1, 10 do texts[k] = string.rep(string.char(64 + k), 4096) end\n\
             for i = 1, 2000 do t[i] = texts[(i * 7) % 10 + 1] end\n\
             table.sort(t)\n\
             local n = 0\n\
             for i = 2, #t do if t[i - 1] <= t[i] then n += 1 end end",
            1999.0,
        ),
        (
            "Recurring",
            "local texts, t = {}, {}\n\
             for k = 1, 10 do texts[k] = string.rep(string.char(64 + k), 4096) end\n\
             for i = 1, 8000 do t[i] = texts[(i * 7) % 10 + 1] end\n\
             table.sort(t)\n\
             local n = 0\n\
             for i = 2, #t do if t[i - 1] <= t[i] then n += 1 end end",
            7999.0,
        ),
        (
            "Shared",
            "local pads, n = {}, 0\n\
             for k = 1, 4 do pads[k] = string.rep(\"x\", 400 - k) end\n\
             for round = 1, 3 do\n\
                 local t = {}\n\
                 for i = 1, 2000 do\n\
                     local s = tostring((i * 7919 + round) % 9973)\n\
                     t[i] = pads[#s] .. s\n\
                 end\n\
                 table.sort(t)\n\
                 if t[1] < t[2] and t[1999] < t[2000] then n += #t end\n\
             end",
            6000.0,
        ),
        (
            "Mixed",
            "local s, t = string.rep(\"x\", 4096), {}\n\
             for i = 1, 2001 do t[i] = s end\n\
             t[900] = 1\n\
             local n = 0\n\
             for i = 1, 8 do if not pcall(table.sort, t) then n += 1 end end",
            8.0,
        ),
    ];
    // Descriptions of 2,000 and 5,000 numbers, each with 64 to 4,096 bytes after it, and of 8,000
    // with 32 to 2,048: making 9 MB of descriptions would spend most of a budget on their bytes.
    let described = [
        ("Described", 2000, 64),
        ("Listed", 5000, 64),
        ("Catalogued", 8000, 32),
    ]
    .map(|(name, n, least)| {
        let body = format!(
            "local pieces, len = {{}}, {least}\n\
             for k = 1, 7 do pieces[k] = string.rep(\"x\", len) len *= 2 end\n\
             local t = {{}}\n\
             for i = 1, {n} do\n\
                 t[i] = tostring((i * 7919) % 20011) .. \" \" .. pieces[i % 7 + 1]\n\
             end\n\
             table.sort(t)\n\
             local n = 0\n\
             for i = 2, #t do if t[i - 1] < t[i] then n += 1 end end"
        );
        (name, body, f64::from(n - 1))
    });
    let fair = (fair
        .iter()
        .map(|&(name, body, n)| (name, body.to_owned(), n)))
    .chain(described);
    let fair: Vec<(&str, String, f64)> = fair.collect();
    let texts: Vec<(String, String)> = (fair.iter())
        .map(|(name, body, _)| {
            let text = format!("{body}\nreturn gg.declare(\"{name}\", {{ n = n }})\n");
            (format!("scripts/{}.luau", name.to_lowercase()), text)
        })
        .collect();
    let scripts: Vec<(&str, &str)> = (texts.iter())
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let (cx, _host) = loaded(&dir, &scripts);
    for (name, _, n) in fair {
        assert_eq!(
            default(cx.world(), name, "n"),
            Some(Value::F64(n)),
            "{name}"
        );
    }
}

/// The engine's own functions pay for their arguments before they read them, so a loop of calls on
/// long strings or big tables fails past its budget, as one that never ends does. Each case's
/// second line holds the calls, which a chunk may make: each fails, caught, but its arguments are
/// paid for first.
///
/// - `gg.hex` and `gg.component` read their string, `gg.data` its kind's and name's.
/// - `print` makes text of each value.
/// - `gg.send` reads each field of its event, and `gg.spawn` each component's. `gg.add` reads a
///   newtype's value given bare, such as a name.
/// - `gg.fits` checks each tile of its footprint, whose sides may be numeric strings, which mlua
///   reads as numbers.
/// - `gg.component` of a name no type has lists the world's types, whose names a script made
///   long.
///
/// Where they cost one interrupt at any size, each loaded in a fraction of a second. Where
/// `gg.fits` read only numbers, the strings' case loaded, and where `gg.component`'s list went
/// unpaid, the loop of its errors reached the chunk's end.
#[test]
fn engine_calls_pay_for_their_arguments() {
    let cases = [
        (
            "hex",
            "local s = string.rep(\"#\", 1048576)\nfor i = 1, 16 do pcall(gg.hex, s) end",
        ),
        (
            "component",
            "local s = string.rep(\"C\", 1048576)\nfor i = 1, 16 do pcall(gg.component, s) end",
        ),
        (
            "data",
            "local s = string.rep(\"k\", 1048576)\nfor i = 1, 16 do local d = gg.data(s, s) end",
        ),
        (
            "print",
            "local t = table.create(40000, 1)\nfor i = 1, 2 do print(unpack(t)) end",
        ),
        (
            "send",
            "local t = {} for i = 1, 20000 do t[\"k\" .. i] = i end\n\
             for i = 1, 2 do pcall(gg.send, gg.entity, \"e\", t) end",
        ),
        (
            "spawn",
            "local t = {} for i = 1, 20000 do t[\"k\" .. i] = i end\n\
             for i = 1, 2 do pcall(gg.spawn, { Big = t }) end",
        ),
        (
            "add",
            "local s = string.rep(\"n\", 8388608)\n\
             for i = 1, 2 do pcall(gg.add, gg.entity, \"Name\", s) end",
        ),
        (
            "fits",
            "local _ = 0\nfor i = 1, 200 do pcall(gg.fits, vector.create(0, 0, 0), 64, 64) end",
        ),
        (
            "fits by strings",
            "local _ = 0\n\
             for i = 1, 200 do pcall(gg.fits, vector.create(0, 0, 0), \"64\", \"64\") end",
        ),
        (
            "component's list of types",
            "local Long = gg.declare(string.rep(\"T\", 65536), {})\n\
             for i = 1, 200 do pcall(gg.component, \"Nope\") end",
        ),
    ];
    check_call_budgets("engine", &cases);
}

/// What a table's walk pays doesn't hang on the order `lua_rawiter` gives its entries, which a
/// table keyed by tables goes through by address: its bytes pay in whole interrupts as the walk
/// goes, the rest carried. So `gg.send` of 2,000 fields of varied names pays 32 interrupts an
/// entry, and one for each 8 bytes of all the names, rounded up once, beside an empty table of the
/// same room, 2,048 slots, which pays for its room alike.
///
/// Where each batch of 1,024 entries rounded its bytes up, the walk paid more, by an amount that
/// hung on the order.
#[test]
fn a_table_s_walk_pays_for_its_bytes_rounded_once() {
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let mut spent = |sent: &str| {
        let text = format!(
            "local t, empty = {{}}, table.create(2048)\n\
             for i = 1, 2000 do t[\"k\" .. i] = true end\n\
             pcall(gg.send, gg.entity, \"e\", {sent})"
        );
        let _ = called::<()>(&mut host, &mut world, &text, ());
        u64::from(BUDGET - host.shared.budget.get())
    };
    let walked = spent("t") - spent("empty");
    let bytes: u64 = (1..=2000u64).map(|i| 1 + i.to_string().len() as u64).sum();
    assert_eq!(walked, 32 * 4000 + bytes.div_ceil(8));
}

/// The engine's searches answer as Luau's own do, their errors' messages included: `string.find`,
/// plain and not, `string.match`, `string.gmatch`, `string.gsub` with each kind of replacement,
/// `utf8.offset`, and `string.split` by patterns, replacements, which may be empty, and `,`.
/// Patterns and texts are drawn from pieces that make a pattern's corners: sets and their escapes,
/// classes, captures, `%b`, `%f`, back-references, anchors and malformed patterns, and texts with
/// zeros and UTF-8's continuation bytes.
#[test]
fn searches_answer_as_luau_s_own() {
    const PIECES: [&str; 48] = [
        "a", "b", "x", ".", "%a", "%d", "%s", "%w", "%p", "%A", "%l", "%u", "%c", "%x", "%z",
        "[ab]", "[^a]", "[a-c]", "[%a_]", "[]]", "[^]]", "[a-]", "[", "]", "*", "+", "-", "?", "^",
        "$", "%b()", "%bab", "%b", "%f[%a]", "%f[%W]", "%f", "%1", "%2", "%0", "()", "(", ")",
        "%%", "%", "%.", " ", "\n", "[%]]",
    ];
    const TEXT: [&[u8]; 14] = [
        b"a",
        b"b",
        b"x",
        b"(",
        b")",
        b" ",
        b"1",
        b"_",
        b"]",
        b"%",
        b"\n",
        "é".as_bytes(),
        b"\x80",
        b"\0",
    ];
    const REPLACEMENTS: [&str; 8] = ["%0", "%1", "%2", "x", "%%", "%", "", "%a"];
    let compare = r##"
        local function show(...)
            local shown = {}
            for i = 1, select("#", ...) do
                local value = select(i, ...)
                shown[i] = type(value) .. ":" .. tostring(value)
            end
            return table.concat(shown, ",")
        end
        local function all(s, p)
            local got = {}
            for a, b in string.gmatch(s, p) do
                got[#got + 1] = tostring(a) .. "/" .. tostring(b)
                if #got > 64 then break end
            end
            return table.concat(got, ";")
        end
        local function pieces(...)
            local list = string.split(...)
            return #list, table.concat(list, "\2")
        end
        return function(s, p, init, r, n)
            return table.concat({
                show(pcall(string.find, s, p, init)),
                show(pcall(string.find, s, p, init, true)),
                show(pcall(string.match, s, p, init)),
                show(pcall(all, s, p)),
                show(pcall(string.gsub, s, p, r)),
                show(pcall(string.gsub, s, p, r, n)),
                show(pcall(string.gsub, s, p, function(a, b) return b or a end)),
                show(pcall(string.gsub, s, p, { a = "A", ["("] = false, x = 1 })),
                show(pcall(string.gsub, s, p, 7)),
                show(pcall(utf8.offset, s, n - 2, init)),
                show(pcall(pieces, s, p)),
                show(pcall(pieces, s, r)),
                show(pcall(pieces, s)),
            }, "|")
        end
    "##;
    let luau = mlua::Lua::new();
    let ours = mlua::Lua::new();
    hooks::check_library(&ours).expect("Luau's libraries");
    let compared = |lua: &mlua::Lua| {
        let chunk = lua.load(compare).set_name("=searches");
        chunk.eval::<mlua::Function>().expect("loads")
    };
    let (theirs, mine) = (compared(&luau), compared(&ours));
    let mut seed = 11u64;
    let mut below = |n: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) % n as u64) as usize
    };
    for _ in 0..6000 {
        let pattern: String = (0..1 + below(6))
            .map(|_| PIECES[below(PIECES.len())])
            .collect();
        let text: Vec<u8> = (0..below(17))
            .flat_map(|_| TEXT[below(TEXT.len())].iter().copied())
            .collect();
        let replacement: String = (0..below(3))
            .map(|_| REPLACEMENTS[below(REPLACEMENTS.len())])
            .collect();
        let init = [
            None,
            Some(1),
            Some(2),
            Some(-1),
            Some(-3),
            Some(0),
            Some(40),
        ][below(7)];
        let n = below(5) as i64;
        let answer = |lua: &mlua::Lua, function: &mlua::Function| {
            let s = lua.create_string(&text).expect("a string");
            let args = (s, pattern.as_str(), init, replacement.as_str(), n);
            let answer = function.call::<mlua::LuaString>(args).expect("compared");
            String::from_utf8_lossy(&answer.as_bytes()).into_owned()
        };
        assert_eq!(
            answer(&ours, &mine),
            answer(&luau, &theirs),
            "{:?} in {:?} from {init:?}, replaced by {replacement:?}, {n}",
            pattern,
            String::from_utf8_lossy(&text)
        );
    }
}

/// `table.sort` answers as Luau's own, its errors included: of strings without a comparator, which
/// the engine sorts, and of lists that mix numbers in, which Luau sorts with the engine's
/// comparison and fails as it fails them. The strings share starts of many lengths, hold zeros and
/// bytes past ASCII, and repeat, and some lists are long. So do a sort with a comparator, one of
/// numbers, and those Luau refuses: of a read-only table, and of what isn't a table.
#[test]
fn sorts_answer_as_luau_s_own() {
    let compare = r#"
        return function(t)
            local ok, error = pcall(table.sort, t)
            if not ok then
                return "error: " .. tostring(error)
            end
            local shown = {}
            for i = 1, #t do
                shown[i] = type(t[i]) .. ":" .. tostring(t[i])
            end
            return table.concat(shown, "|")
        end
    "#;
    let luau = mlua::Lua::new();
    let ours = mlua::Lua::new();
    hooks::check_library(&ours).expect("Luau's libraries");
    let compared = |lua: &mlua::Lua| {
        let chunk = lua.load(compare).set_name("=sorts");
        chunk.eval::<mlua::Function>().expect("loads")
    };
    let (theirs, mine) = (compared(&luau), compared(&ours));
    let starts: [&[u8]; 6] = [b"", b"a", &[b'x'; 31], &[b'x'; 32], &[b'x'; 70], b"\0\x80"];
    let mut seed = 5u64;
    let mut below = |n: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) % n as u64) as usize
    };
    let fixed = r#"
        local function caught(...)
            local ok, error = pcall(...)
            return tostring(ok) .. ":" .. tostring(error)
        end
        local by = { "b", "c", "a" }
        table.sort(by, function(a, b) return a > b end)
        local unset = { "b", "a" }
        table.sort(unset, nil)
        local numbers = { 3, 1, 2 }
        table.sort(numbers)
        return table.concat({
            caught(table.sort, table.freeze({ "b", "a" })),
            caught(table.sort, "list"),
            caught(table.sort, { "b", "a" }, 5),
            table.concat(by), table.concat(unset), table.concat(numbers, ","),
        }, "|")
    "#;
    let answered = |lua: &mlua::Lua| {
        let chunk = lua.load(fixed).set_name("=fixed");
        chunk.eval::<String>().expect("sorted")
    };
    assert_eq!(answered(&ours), answered(&luau));
    for _ in 0..2000 {
        let mixed = below(4) == 0;
        let length = if below(4) == 0 { below(400) } else { below(40) };
        let values: Vec<Option<Vec<u8>>> = (0..length)
            .map(|_| {
                if mixed && below(8) == 0 {
                    return None;
                }
                let mut value = starts[below(starts.len())].to_vec();
                value.extend((0..below(4)).map(|_| b"ab\0\xff"[below(4)]));
                Some(value)
            })
            .collect();
        let answer = |lua: &mlua::Lua, function: &mlua::Function| {
            let t = lua.create_table().expect("a table");
            for (at, value) in (1..).zip(&values) {
                let set = match value {
                    Some(bytes) => t.raw_set(at, lua.create_string(bytes).expect("a string")),
                    None => t.raw_set(at, at),
                };
                set.expect("set");
            }
            let answer = function.call::<mlua::LuaString>(t).expect("compared");
            String::from_utf8_lossy(&answer.as_bytes()).into_owned()
        };
        assert_eq!(answer(&ours, &mine), answer(&luau, &theirs), "{values:?}");
    }
}

/// The engine's sort of strings keeps its room between sorts. So a script that sorts a list each
/// tick allocates nothing after its first sort, as Luau's sort allocated nothing.
///
/// Where it kept room for 4,096 strings only, a sort of 5,000 allocated each time.
#[test]
fn a_sort_of_strings_allocates_only_as_its_list_outgrows_those_before() {
    let lua = mlua::Lua::new();
    hooks::check_library(&lua).expect("Luau's libraries");
    let function = |text: &str| lua.load(text).eval::<mlua::Function>().expect("loads");
    let idle = function("return function() end");
    let sort = function(
        "local list = {}\n\
         for i = 1, 5000 do list[i] = tostring(5001 - i) end\n\
         return function() table.sort(list) end",
    );
    idle.call::<()>(()).expect("called");
    sort.call::<()>(()).expect("sorted");
    let (called, ran) = crate::allocations::counted(|| idle.call::<()>(()));
    ran.expect("called");
    let (sorted, ran) = crate::allocations::counted(|| sort.call::<()>(()));
    ran.expect("sorted");
    assert_eq!(sorted, called, "a call allocates {called} times");
}

/// A field's read by a string key, which no field has, names the key by its first 64 bytes. So a
/// read, which pays nothing for its key, makes no more of a long one.
#[test]
fn a_read_by_a_string_names_its_first_bytes() {
    let lua = mlua::Lua::new();
    let key = Lua_::String(lua.create_string("k".repeat(1 << 20)).expect("a string"));
    let Err(error) = super::fields::field_of(&std::collections::BTreeMap::new(), &key) else {
        panic!("a string is no field's handle")
    };
    let message = error.to_string();
    assert!(
        message.contains(&format!("`{}`", "k".repeat(64))),
        "{message}"
    );
    assert!(message.len() < 512, "{} bytes", message.len());
}

/// A table of handles' read of a string key it lacks names the key by its first 64 bytes too, so
/// the error caught of a long key stays short. The read pays for the names its error lists, so a
/// loop of such reads of a type whose script made its field's name long runs past its budget.
///
/// Where the error named the whole key, it held all of it. Where the names went unpaid, the loop
/// loaded.
#[test]
fn a_table_of_handles_names_a_key_it_lacks_by_its_first_bytes() {
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    let read = "local Mover = gg.component(\"Mover\")\n\
                local _, error = pcall(function() return Mover[string.rep(\"k\", 1048576)] end)\n\
                return tostring(error)";
    let message: String = called(&mut host, &mut world, read, ()).expect("caught");
    let named = format!("`Mover` has no field `{}`", "k".repeat(64));
    assert!(message.contains(&named), "{message}");
    assert!(message.len() < 512, "{} bytes", message.len());
    let long = "local Long = gg.declare(\"Long\", { [string.rep(\"f\", 65536)] = 0 })\n\
                for i = 1, 200 do pcall(function() return Long.missing end) end\n\
                return Long";
    let message = refused("long-field", long).to_string();
    let over = "scripts/refused.luau:2: the call into the script ran past its budget";
    assert!(message.contains(over), "{message}");
}

/// `gg.component` and `gg.declare` pay for each table of handles they make, each handle and the
/// names they copy, before they make any. So a loop of `gg.component` of a type of 32 fields runs
/// past its budget, as one that never ends does, and one of 32 calls fits.
///
/// Where a table of handles cost one interrupt at any size, the loop of 400 loaded.
#[test]
fn a_table_of_handles_pays_for_each_handle() {
    let wide = |calls: u32| {
        format!(
            "local t = {{}} for i = 1, 32 do t[\"f\" .. i] = 0 end\n\
             local Wide = gg.declare(\"Wide\", t)\n\
             for i = 1, {calls} do local w = gg.component(\"Wide\") end\n\
             return Wide"
        )
    };
    ran("wide-fits", &wide(32)).expect("32 calls fit");
    let message = refused("wide", &wide(400)).to_string();
    let over = "scripts/refused.luau:3: the call into the script ran past its budget";
    assert!(message.contains(over), "{message}");
}

/// A type's handles share one copy of its name, which a script may have declared long: the 200
/// handles of a type of a 64 KiB name keep one, whether a script declares the type or reaches it.
/// A handle a later table makes, of a field the type gained, shares it too.
///
/// Where each handle copied the name, they kept 13 MB of it, for the 64 KiB their table paid for.
#[test]
fn a_type_s_handles_share_one_copy_of_its_name() {
    let wide = format!("W{}", "x".repeat((1 << 16) - 1));
    let declaring = "local fields = {}\n\
        for i = 1, 200 do fields[string.format(\"f%03d\", i)] = 0 end\n\
        return gg.declare(w, fields)";
    let reaching = "local W = gg.component(w)\n\
        local again = gg.component(w)\n\
        assert(W.f001 == again.f001)";
    let mut world = World::default();
    let [mut declarer, mut reacher] = [(); 2].map(|()| {
        let host = Host::new(None).expect("Luau starts");
        let globals = host.lua.globals();
        globals.raw_set("w", wide.as_str()).expect("a global");
        host
    });
    let declared = declarer.load(&mut world, "scripts/wide.luau", declaring.to_owned());
    assert_eq!(declared.expect("declared"), wide);
    called::<()>(&mut reacher, &mut world, reaching, ()).expect("reached");
    // How many handles `host` keeps, and how many copies of their types' names.
    let kept = |host: &Host| {
        let fields = host.shared.fields.borrow();
        let names: std::collections::BTreeSet<*const u8> = (fields.values())
            .map(|field| field.component.as_ptr())
            .collect();
        (fields.len(), names.len())
    };
    assert_eq!(kept(&declarer), (200, 1), "the declarer's");
    assert_eq!(kept(&reacher), (200, 1), "the reacher's");
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let wider = (1..=201).map(|i| number(format!("f{i:03}"))).collect();
    let id = world.component_named(&wide).expect("declared");
    world.redeclare(id, "A test's.", wider).expect("redeclared");
    let gained = "assert(gg.component(w).f201)";
    called::<()>(&mut reacher, &mut world, gained, ()).expect("reached");
    assert_eq!(kept(&reacher), (201, 1), "the reacher's, a field more");
}

/// Copying a MiB through a field 64 times spends the tick's budget. The next tick can copy it once.
fn check_string_field_budget(body: &str, initial: String) {
    let mut host = Host::new(None).expect("Luau starts");
    host.limit_budget();
    let logged = crate::testing::logged();
    let mut world = World::default();
    let text = format!(
        "local Label = gg.declare(\"Label\", {{ times = 64, text = \"\", ticks = 0 }})\n\
         function Label.tick(entity, dt)\n\
             {body}\n\
             entity[Label.ticks] += 1\n\
         end\n\
         return Label\n"
    );
    host.load(&mut world, "scripts/label.luau", text)
        .expect("loads");
    let label = world.spawn(());
    world.add_default(label, "Label").expect("added");
    world
        .set_field(label, "Label", "text", &Value::String(initial))
        .expect("set");
    let ticks = |world: &World| world.get_field(label, "Label", "ticks").expect("a field");
    host.run(&mut world);
    assert_eq!(ticks(&world), Value::F64(0.0));
    assert_eq!(host.shared.budget.get(), 0, "the tick spent its budget");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["script.error"]);
    world
        .set_field(label, "Label", "times", &Value::F64(1.0))
        .expect("set");
    host.run(&mut world);
    assert_eq!(ticks(&world), Value::F64(1.0), "one copy fits");
}

#[test]
fn a_field_s_write_pays_for_its_string() {
    check_string_field_budget(
        "local s = string.rep(\"w\", 1048576)\n\
         for i = 1, entity[Label.times] do entity[Label.text] = s end",
        String::new(),
    );
}

#[test]
fn a_field_s_read_pays_for_its_string() {
    check_string_field_budget(
        "local n = 0\n\
         for i = 1, entity[Label.times] do n += #entity[Label.text] end\n\
         assert(n == entity[Label.times] * 1048576)",
        "r".repeat(1 << 20),
    );
}

/// The engine's errors name a script's string by its first 64 bytes, so an error caught of a long
/// one holds little of it, and making the error takes little. Each call is a game's and a
/// grantless mod's, which a grant refuses before reading further.
///
/// Where they named the whole string, each error held all 64 KiB of it, or six times that where it
/// escaped each control byte.
#[test]
fn errors_name_a_script_s_strings_by_their_first_bytes() {
    let calls = [
        "gg.set_tile(at, s)",
        "gg.set_floor(at, s)",
        "gg.carve(at, 1, s)",
        "gg.play(mover, s)",
        "gg.change_scene(s)",
        "gg.set_param(mover, s, 1)",
        "gg.set_param(mover, s, {})",
        "gg.component(s)",
        "gg.send(mover, s, {})",
        "gg.send(gone, s, {})",
        "gg.send(mover, s, { [1] = 1 })",
        "gg.send(mover, \"e\", { [s] = {} })",
        "gg.send(mover, \"e\", nil, { [s] = 1 })",
        "gg.add(mover, s)",
        "gg.add(mover, s, { [1] = 1 })",
        "gg.remove(mover, s)",
        "gg.spawn({ [s] = {} })",
        "gg.spawn({ [s] = 1 })",
        "gg.spawn({ Mover = { [s] = 1 } })",
        "gg.spawn(nil, { prefab = s })",
        "gg.each(s)",
        "gg.has(mover, s)",
        "gg.tween(mover, Mover.angle, 1, 1, { [s] = 1 })",
        "gg.tween(mover, Mover.angle, 1, 1, { [s] = {} })",
        "gg.tween(mover, Mover.angle, 1, 1, { curve = s })",
        "gg.play_sound(\"bell\", nil, { [s] = 1 })",
        "gg.play_sound(\"bell\", nil, { [s] = {} })",
        "gg.save(\"kept\", { [s] = print })",
    ];
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mover = handle(world.spawn(Mover::new()).to_bits());
    let gone = world.spawn(());
    world.despawn(gone).expect("alive");
    let gone = handle(gone.to_bits());
    let grantless = Held::new("grantless".to_owned(), crate::grant::Grant::default());
    let hosts = [
        ("a game's", Host::new(None)),
        ("a mod's", Host::new(Some((grantless, 1 << 26)))),
    ];
    let mut failed = std::collections::BTreeSet::new();
    for (whose, host) in hosts {
        let mut host = host.expect("Luau starts");
        let globals = host.lua.globals();
        globals.raw_set("mover", mover).expect("a global");
        globals.raw_set("gone", gone).expect("a global");
        for call in calls {
            // A mod without a grant reaches no `Mover`.
            let text = format!(
                "local reached, Mover = pcall(gg.component, \"Mover\")\n\
                 if not reached then Mover = {{}} end\n\
                 local at, s = vector.create(0, 0, 0), string.rep(\"\\1\", 65536)\n\
                 local ok, error = pcall(function() {call} end)\n\
                 return ok, tostring(error)"
            );
            let ran = called::<(bool, String)>(&mut host, &mut world, &text, ());
            let (ok, message) = ran.unwrap_or_else(|error| panic!("{whose} {call}: {error}"));
            if ok {
                continue;
            }
            failed.insert(call);
            assert!(
                message.len() < 2048,
                "{whose} {call}: {} bytes",
                message.len()
            );
        }
    }
    let passed: Vec<&str> = calls
        .into_iter()
        .filter(|call| !failed.contains(call))
        .collect();
    assert!(passed.is_empty(), "these fail for neither: {passed:?}");
    // Calls a chunk alone makes. A path that resolves names no module loaded. A default that isn't
    // finite is refused under names that are identifiers, `t`'s and `f`'s.
    let chunks = [
        "require(s)",
        "require(\"./\" .. s)",
        "gg.declare(s, {})",
        "gg.declare(\"Wide\", { [s] = 0 })",
        "gg.declare(\"Wide\", { x = 0 }, { on = s })",
        "gg.declare(t, { [f] = 0 / 0 })",
        "gg.declare(t, { [f] = vector.create(0 / 0, 0, 0) })",
    ];
    for chunk in chunks {
        let text = format!(
            "local s = string.rep(\"\\1\", 65536)\n\
             local t, f = string.rep(\"T\", 65536), string.rep(\"f\", 65536)\n\
             local ok, error = pcall(function() {chunk} end)\n\
             return gg.declare(\"Late\", {{ n = if ok then 0 else #tostring(error) }})"
        );
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        host.load(&mut world, "scripts/long.luau", text)
            .expect("loads");
        let Some(Value::F64(n)) = default(&world, "Late", "n") else {
            panic!("{chunk}: no length")
        };
        assert!(n > 0.0 && n < 2048.0, "{chunk}: {n} bytes");
    }
}

/// An error past the budget names the script's file by its path's first 64 bytes, as the engine's
/// other errors name a file loading, though Luau's name of it holds 255.
///
/// Where it took Luau's name whole, it named the file by 255 bytes.
#[test]
fn an_error_past_the_budget_names_the_file_by_its_first_bytes() {
    let path = format!("scripts/{}.luau", "q".repeat(1 << 16));
    let mut host = Host::new(None).expect("Luau starts");
    let mut world = World::default();
    let loaded = host.load(&mut world, &path, "while true do end".to_owned());
    let message = loaded.expect_err("past the budget").to_string();
    let says = format!("{}:1: the call into the script ran past", &path[..64]);
    let end = &message[message.len().saturating_sub(1 << 10)..];
    assert!(message.contains(&says), "{end}");
}

/// Errors name the types and fields scripts declared by their first bytes, and list their first
/// names, however many and however long scripts made them.
///
/// The world holds `W`, a type of a 64 KiB name, with `F`, a field of a 64 KiB name, and 200
/// fields of 60 bytes; and 100 types of 1 KiB names, each with `F`. Each call fails on a game's
/// VM, or on a mod's granted `read`, which writes nothing, or `write:W`, which reads nothing. So
/// do a handle whose field the world no longer has, and a mod's cancel of a job that holds a `W`.
#[test]
fn errors_name_declared_types_and_fields_by_their_first_bytes() {
    use crate::grant::Grant;

    let long = |first: char| format!("{first}{}", "x".repeat((1 << 16) - 1));
    let (wide, far) = (long('W'), long('f'));
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mut fields: Vec<_> = (0..200).map(|i| number(format!("f{i:059}"))).collect();
    fields.push(number(far.clone()));
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    world.declare(&wide, "A test's.", fields).expect("declared");
    for i in 0..100 {
        let fields = vec![number(far.clone())];
        world
            .declare(&format!("T{i:01023}"), "A test's.", fields)
            .expect("declared");
    }
    let mover = handle(world.spawn(Mover::new()).to_bits());
    let widened = world.spawn(());
    world.add_default(widened, &wide).expect("added");
    let widened = handle(widened.to_bits());
    let calls = [
        "e[W[F]] = \"x\"",
        "e[W[F]] = 1",
        "local _ = e[W[F]]",
        "local _ = m[W[F]]",
        "local _ = W.nope",
        "local _ = W[1]",
        "gg.component(\"Nope\")",
        "gg.add(m, \"Nope\")",
        "gg.add(m, F)",
        "gg.add(e, w)",
        "gg.remove(m, w)",
        "gg.has(m, \"Nope\")",
        "gg.each(\"Nope\")",
        "gg.spawn({ [w] = { nope = 1 } })",
        "gg.spawn({ [w] = { [F] = \"x\" } })",
        "gg.tween(e, W[F], \"x\", 1)",
    ];
    let held = |name: &str, grant: &str| {
        let grant = Grant::parse([grant]).expect("a grant");
        Host::new(Some((Held::new(name.to_owned(), grant), 1 << 26)))
    };
    let hosts = [
        ("a game's", Host::new(None)),
        ("a reader's", held("reader", "read")),
        ("a writer's", held("writer", &format!("write:{wide}"))),
    ];
    let mut failed = std::collections::BTreeSet::new();
    for (whose, host) in hosts {
        let mut host = host.expect("Luau starts");
        let globals = host.lua.globals();
        globals.raw_set("m", mover).expect("a global");
        globals.raw_set("e", widened).expect("a global");
        globals.raw_set("w", wide.as_str()).expect("a global");
        globals.raw_set("F", far.as_str()).expect("a global");
        for call in calls {
            let text = format!(
                "local reached, W = pcall(gg.component, w)\n\
                 if not reached then W = {{}} end\n\
                 local ok, error = pcall(function() {call} end)\n\
                 return ok, tostring(error)"
            );
            let ran = called::<(bool, String)>(&mut host, &mut world, &text, ());
            let (ok, message) = ran.unwrap_or_else(|error| panic!("{whose} {call}: {error}"));
            if ok {
                continue;
            }
            failed.insert(call);
            // Two lists of 2 KiB at most, and a few names of 64 bytes.
            assert!(
                message.len() < 5 << 10,
                "{whose} {call}: {} bytes",
                message.len()
            );
        }
    }
    let passed: Vec<&str> = calls
        .into_iter()
        .filter(|call| !failed.contains(call))
        .collect();
    assert!(passed.is_empty(), "these fail for none: {passed:?}");
    // A handle whose field the world no longer has, as after a restore.
    let mut host = Host::new(None).expect("Luau starts");
    let globals = host.lua.globals();
    globals.raw_set("e", widened).expect("a global");
    globals.raw_set("w", wide.as_str()).expect("a global");
    globals.raw_set("F", far.as_str()).expect("a global");
    let kept = called::<()>(&mut host, &mut world, "W = gg.component(w)", ());
    kept.expect("reached");
    for field in host.shared.fields.get_mut().values_mut() {
        field.id = None;
    }
    let text = "local ok, error = pcall(function() e[W[F]] = 1 end)\nreturn ok, tostring(error)";
    let ran = called::<(bool, String)>(&mut host, &mut world, text, ());
    let (ok, message) = ran.expect("ran");
    assert!(!ok && message.contains("as it was"), "{message}");
    assert!(message.len() < 1 << 10, "{} bytes", message.len());
    // A job whose entity holds a type the mod may not write, which its cancel would despawn.
    let job = world.spawn(crate::Job::default());
    world.add_default(job, &wide).expect("added");
    let mut host = held("jobs", "write:Job").expect("Luau starts");
    let job = handle(job.to_bits());
    host.lua.globals().raw_set("j", job).expect("a global");
    let text = "local ok, error = pcall(gg.cancel_job, j)\nreturn ok, tostring(error)";
    let ran = called::<(bool, String)>(&mut host, &mut world, text, ());
    let (ok, message) = ran.expect("ran");
    assert!(!ok && message.contains("write:W"), "{message}");
    assert!(message.len() < 1 << 10, "{} bytes", message.len());
}

/// Casts a ray, sphere and box down, and a ray past the first hit, keeping each result in its own
/// fields.
const LOOK: &str = r#"
local Look = gg.declare("Look", {
    hit = gg.entity,
    point = vector.create(0, 0, 0),
    normal = vector.create(0, 0, 0),
    distance = -1,
    through = gg.entity,
    ball = -1,
    boxed = -1,
    missed = true,
    flat = "",
})

local down = vector.create(0, -1, 0)

function Look.tick(entity, dt)
    local from = vector.create(0.25, 5, -0.25)
    local hit, point, normal, distance = gg.cast_ray(from, down)
    entity[Look.hit] = hit
    entity[Look.point] = point
    entity[Look.normal] = normal
    entity[Look.distance] = distance
    entity[Look.through] = gg.cast_ray(from, down, 10, hit)
    local _, _, _, ball = gg.cast_sphere(0.5, from, down)
    entity[Look.ball] = ball
    local _, _, _, boxed = gg.cast_box(vector.create(1, 1, 1), gg.quat.identity, from, down, nil, gg.entity)
    entity[Look.boxed] = boxed
    entity[Look.missed] = gg.cast_capsule(2, 0.5, gg.quat.identity, from, down, 2) == nil
    local _, message = pcall(gg.cast_ray_2d, from, down)
    entity[Look.flat] = tostring(message)
end

return Look
"#;

/// A script casts through the world's 3D colliders like code does.
///
/// - A ray's first hit (entity, point, normal, distance).
/// - A ray past a named entity.
/// - A swept sphere, box and capsule (nil on no hit within the distance).
/// - A 2D cast, which fails and names the 3D one.
#[test]
fn a_script_casts_through_the_world_s_colliders() {
    use crate::{BodyType, BoxCollider3D, RigidBody3D, Transform, step_physics};

    let dir = Scratch::new("luau-casts");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/look.luau", LOOK)]);
    let world = cx.world_mut();
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let at = |translation, scale| Transform {
        translation,
        scale,
        ..Transform::IDENTITY
    };
    let floor_at = at(DVec3::ZERO, Vec3::new(10.0, 1.0, 10.0));
    let floor = world.spawn((floor_at, fixed, BoxCollider3D::default()));
    let boxed_at = at(DVec3::new(0.0, 1.0, 0.0), Vec3::ONE);
    let boxed = world.spawn((boxed_at, fixed, BoxCollider3D::default()));
    step_physics(world);
    let looker = world.spawn(());
    world.add_default(looker, "Look").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(looker, "Look", name).expect("a field");
    let some = |entity| Value::Option(Some(Box::new(Value::Entity(entity))));
    assert_eq!(field("hit"), some(boxed));
    assert_eq!(field("point"), Value::Vec3(Vec3::new(0.25, 1.5, -0.25)));
    assert_eq!(field("normal"), Value::Vec3(Vec3::Y));
    assert_eq!(field("distance"), Value::F64(3.5));
    assert_eq!(field("through"), some(floor));
    let near = |name, want: f64| match field(name) {
        Value::F64(got) => assert!((got - want).abs() < 1e-3, "{name}: {got}, not {want}"),
        other => panic!("{name}: {other:?}"),
    };
    near("ball", 3.0);
    near("boxed", 3.0);
    assert_eq!(field("missed"), Value::Bool(true));
    let Value::String(message) = field("flat") else {
        panic!("{:?}", field("flat"));
    };
    let told = message.contains("[script.bad_argument]") && message.contains("call `gg.cast_ray`");
    assert!(told, "{message}");
}

/// Casts a ray, circle and box to the right in 2D, and in 3D, where nothing is.
const PEER: &str = r#"
local Peer = gg.declare("Peer", {
    hit = gg.entity,
    point = vector.create(0, 0, 0),
    normal = vector.create(0, 0, 0),
    distance = -1,
    through = true,
    ball = -1,
    boxed = -1,
    solid = "",
})

local right = vector.create(3, 0, 0)

function Peer.tick(entity, dt)
    local from = vector.create(-5, 0.25, 7)
    local hit, point, normal, distance = gg.cast_ray_2d(from, right)
    entity[Peer.hit] = hit
    entity[Peer.point] = point
    entity[Peer.normal] = normal
    entity[Peer.distance] = distance
    entity[Peer.through] = gg.cast_ray_2d(from, right, 10, hit) ~= nil
    local _, _, _, ball = gg.cast_circle_2d(0.5, from, right)
    entity[Peer.ball] = ball
    local size = vector.create(1, 1, 0)
    local _, _, _, boxed = gg.cast_box_2d(size, gg.quat.from_rotation_z(math.pi / 2), from, right)
    entity[Peer.boxed] = boxed
    local _, message = pcall(gg.cast_ray, from, right)
    entity[Peer.solid] = tostring(message)
end

return Peer
"#;

/// A script casts through the world's 2D colliders like code does, wherever its points are in z. A 3D
/// cast there, which would never hit, fails and names the 2D one. It fails though the world had a 3D
/// body once, as it does for a peer who joined since.
#[test]
fn a_script_casts_in_2d() {
    use crate::{BodyType, BoxCollider2D, RigidBody2D, RigidBody3D, Transform, step_physics};

    let dir = Scratch::new("luau-casts-2d");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/peer.luau", PEER)]);
    let world = cx.world_mut();
    let fixed = RigidBody2D {
        body_type: BodyType::Static,
        ..RigidBody2D::default()
    };
    let wall = world.spawn((Transform::IDENTITY, fixed, BoxCollider2D::default()));
    let gone = world.spawn((Transform::IDENTITY, RigidBody3D::default()));
    step_physics(world);
    world.despawn(gone).expect("alive");
    let peer = world.spawn(());
    world.add_default(peer, "Peer").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(peer, "Peer", name).expect("a field");
    let hit = Value::Option(Some(Box::new(Value::Entity(wall))));
    assert_eq!(field("hit"), hit);
    assert_eq!(field("point"), Value::Vec3(Vec3::new(-0.5, 0.25, 0.0)));
    assert_eq!(field("normal"), Value::Vec3(Vec3::NEG_X));
    assert_eq!(field("distance"), Value::F64(4.5));
    assert_eq!(field("through"), Value::Bool(false));
    for name in ["ball", "boxed"] {
        match field(name) {
            Value::F64(got) => assert!((got - 4.0).abs() < 1e-3, "{name}: {got}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    let Value::String(message) = field("solid") else {
        panic!("{:?}", field("solid"));
    };
    let told = message.contains("[script.bad_argument]") && message.contains("`gg.cast_ray_2d`");
    assert!(told, "{message}");
}

/// Drives the motor of the joint on its entity at its own speed.
const DRIVE: &str = r#"
local Joint3D = gg.component("Joint3D")
local Drive = gg.declare("Drive", { speed = 0 })

function Drive.tick(entity, dt)
    entity[Joint3D.target_velocity] = entity[Drive.speed]
    entity[Joint3D.damping] = 20
end

return Drive
"#;

/// A script sets a joint motor's target through the joint's fields, and later steps drive the
/// joint by that target. A door hinged about Y turns counterclockwise from above at the script's
/// speed.
#[test]
fn a_script_drives_a_joints_motor_through_its_fields() {
    use crate::{
        BodyType, BoxCollider3D, Joint3D, JointKind3D, RigidBody3D, Transform, step_physics,
    };

    let dir = Scratch::new("luau-joints");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/drive.luau", DRIVE)]);
    let world = cx.world_mut();
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let at = |x| Transform {
        translation: DVec3::new(x, 1.0, 0.0),
        ..Transform::IDENTITY
    };
    let post = world.spawn((at(0.0), fixed, BoxCollider3D::default()));
    let door = (at(1.0), RigidBody3D::default(), BoxCollider3D::default());
    let door = world.spawn(door);
    let hinge = Joint3D {
        body_a: Some(post),
        body_b: Some(door),
        kind: JointKind3D::Revolute,
        anchor_a: Vec3::new(0.5, 0.0, 0.0),
        anchor_b: Vec3::new(-0.5, 0.0, 0.0),
        axis: Vec3::Y,
        ..Joint3D::default()
    };
    let joint = world.spawn(hinge);
    world.add_default(joint, "Drive").expect("added");
    world
        .set_field(joint, "Drive", "speed", &Value::F64(1.0))
        .expect("set");
    for _ in 0..64 {
        host.run(cx.world_mut());
        step_physics(cx.world_mut());
    }
    let world = cx.world();
    let driven = world.get::<Joint3D>(joint).expect("a joint");
    assert_eq!((driven.target_velocity, driven.damping), (1.0, 20.0));
    let turning = world
        .get::<RigidBody3D>(door)
        .expect("a body")
        .angular_velocity;
    assert!(
        turning.abs_diff_eq(Vec3::Y, 0.02),
        "a radian a second about Y: {turning}"
    );
}

/// Sends its agent across the floor and finds a path.
///
/// It keeps the corner count, the end's X, whether the agent had a destination, and whether a
/// path off the floor is found. At the next tick it sees a destination and stops the agent.
const STEER: &str = r#"
local NavAgent = gg.component("NavAgent")
local Steer = gg.declare("Steer", { corners = -1, last = 0, had = true, missed = false })

function Steer.tick(entity, dt)
    entity[Steer.had] = entity[NavAgent.destination] ~= nil
    if entity[Steer.had] then
        entity[NavAgent.destination] = nil
        return
    end
    entity[NavAgent.destination] = vector.create(3, 0, 0)
    local path = gg.find_path(vector.create(-3, 1, 0), vector.create(3, 1, 0))
    entity[Steer.corners] = #path
    entity[Steer.last] = path[#path].x
    entity[Steer.missed] = gg.find_path(vector.create(-3, 1, 0), vector.create(30, 1, 0)) == nil
end

return Steer
"#;

/// A script steers an agent by its destination (a vector or nil) and finds paths over the world's
/// navmesh like code does. A path is an array of corners ending at the end, or nil off the mesh.
#[test]
fn a_script_steers_an_agent_and_finds_paths() {
    use crate::{
        BodyType, BoxCollider3D, NavAgent, NavMeshVolume, RigidBody3D, Transform, step_navigation,
    };

    let dir = Scratch::new("luau-paths");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/steer.luau", STEER)]);
    let world = cx.world_mut();
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let floor = Transform {
        translation: DVec3::new(0.0, -0.5, 0.0),
        scale: Vec3::new(10.0, 1.0, 10.0),
        ..Transform::IDENTITY
    };
    world.spawn((floor, fixed, BoxCollider3D::default()));
    let volume = NavMeshVolume {
        size: Vec3::new(12.0, 4.0, 12.0),
        ..NavMeshVolume::default()
    };
    world.spawn((Transform::IDENTITY, volume));
    step_navigation(world);
    let agent = world.spawn((Transform::IDENTITY, NavAgent::default()));
    world.add_default(agent, "Steer").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(agent, "Steer", name).expect("a field");
    assert_eq!(field("had"), Value::Bool(false));
    assert_eq!(field("corners"), Value::F64(1.0));
    assert_eq!(field("last"), Value::F64(3.0));
    assert_eq!(field("missed"), Value::Bool(true));
    let destination = |world: &World| world.get::<NavAgent>(agent).expect("an agent").destination;
    assert_eq!(destination(world), Some(Vec3::new(3.0, 0.0, 0.0)));
    host.run(cx.world_mut());
    assert_eq!(
        cx.world().get_field(agent, "Steer", "had").ok(),
        Some(Value::Bool(true))
    );
    assert_eq!(destination(cx.world()), None);
}

/// Blasts its map at its first tick, keeping how many tiles went, and whether a `with` of two
/// characters fails.
const BLAST: &str = r#"
local Blast = gg.declare("Blast", { carved = -1, refused = false })

function Blast.tick(entity, dt)
    if entity[Blast.carved] >= 0 then return end
    entity[Blast.carved] = gg.carve(vector.create(1.5, -1.5, 0), 1, ".")
    entity[Blast.refused] = not pcall(gg.carve, vector.create(0, 0, 0), 1, "..")
end

return Blast
"#;

/// A script carves every tile map's solid tiles within a radius, putting its character in their
/// place.
#[test]
fn a_script_carves_terrain() {
    use crate::{Tile, TileMap, Transform};

    let dir = Scratch::new("luau-carve");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/blast.luau", BLAST)]);
    let world = cx.world_mut();
    let map = TileMap {
        tiles: vec!["###".into(); 3],
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let map = world.spawn((Transform::IDENTITY, map));
    world.add_default(map, "Blast").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    assert_eq!(
        world.get_field(map, "Blast", "carved").ok(),
        Some(Value::F64(5.0))
    );
    assert_eq!(
        world.get_field(map, "Blast", "refused").ok(),
        Some(Value::Bool(true))
    );
    let tiles = &world.get::<TileMap>(map).expect("a map").tiles;
    assert_eq!(tiles, &["#.#", "...", "#.#"]);
}

/// Pours sand into its grid once, reading the cell before and after, then paints water only over
/// air, and fails with a negative radius.
const POUR: &str = r#"
local Pour = gg.declare("Pour", { was = "", now = "", poured = -1, watered = -1, outside = "",
    refused = false })

function Pour.tick(entity, dt)
    if entity[Pour.poured] >= 0 then return end
    local at = vector.create(4.5, -4.5, 0)
    entity[Pour.was] = gg.sand(at) or "none"
    entity[Pour.poured] = gg.paint_sand(at, 1, "sand")
    entity[Pour.now] = gg.sand(at) or "none"
    entity[Pour.watered] = gg.paint_sand(at, 2, "water", "air")
    entity[Pour.outside] = gg.sand(vector.create(-1, 0, 0)) or "none"
    entity[Pour.refused] = not pcall(gg.paint_sand, at, -1, "sand")
end

return Pour
"#;

/// A script reads a grid's cells where it points, and paints a circle of a material there, over
/// any or only over one.
#[test]
fn a_script_reads_and_paints_sand() {
    use gg_core::math::Vec4;

    use crate::{Sand, SandMaterial, SandMotion, Transform};

    let dir = Scratch::new("luau-sand");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/pour.luau", POUR)]);
    let world = cx.world_mut();
    let materials = ["air", "sand", "water"]
        .map(|name| SandMaterial::new(name, SandMotion::Powder, 1.0, Vec4::ONE));
    let grid = world.spawn((Transform::IDENTITY, Sand::new(9, 9, materials.to_vec())));
    world.add_default(grid, "Pour").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(grid, "Pour", name).expect("a field");
    assert_eq!(field("was"), Value::String("air".into()));
    assert_eq!(field("now"), Value::String("sand".into()));
    // Cells whose middles are within 1 of the middle of cell 4, 4: it and its four sides.
    assert_eq!(field("poured"), Value::F64(5.0));
    // Within 2: 13 cells, of which 5 are sand.
    assert_eq!(field("watered"), Value::F64(8.0));
    assert_eq!(field("outside"), Value::String("none".into()));
    assert_eq!(field("refused"), Value::Bool(true));
}

/// Digs the tile at x 1.5, y -0.5 once, reading it before, and places a torch past the map's rows.
const DIG: &str = r#"
local Dig = gg.declare("Dig", { was = "", now = "", outside = true, refused = false })

function Dig.tick(entity, dt)
    if entity[Dig.was] ~= "" then return end
    local at = vector.create(1.5, -0.5, 0)
    entity[Dig.was] = gg.tile(at) or "none"
    gg.set_tile(at, " ")
    entity[Dig.now] = gg.tile(at) or "none"
    entity[Dig.outside] = gg.set_tile(vector.create(1.5, -9.5, 0), "*")
    entity[Dig.refused] = not pcall(gg.set_tile, at, "ab")
end

return Dig
"#;

/// A script reads a tile where it points and digs it out; it can't set one past the map.
#[test]
fn a_script_reads_and_digs_tiles() {
    use crate::{Tile, TileMap, Transform};

    let dir = Scratch::new("luau-dig");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/dig.luau", DIG)]);
    let world = cx.world_mut();
    let map = TileMap {
        tiles: vec!["###".into(); 2],
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let map = world.spawn((Transform::IDENTITY, map));
    world.add_default(map, "Dig").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(map, "Dig", name).ok();
    assert_eq!(field("was"), Some(Value::String("#".into())));
    assert_eq!(field("now"), Some(Value::String(" ".into())));
    assert_eq!(field("outside"), Some(Value::Bool(false)));
    assert_eq!(field("refused"), Some(Value::Bool(true)));
    let tiles = &world.get::<TileMap>(map).expect("a map").tiles;
    assert_eq!(tiles, &["# #", "###"]);
}

/// Lays a floor at x 0.5, y -0.5 and reads it, lays and takes up another, and fits footprints.
const BUILD: &str = r#"
local Build = gg.declare("Build", {
    laid = "", taken = false, fits = false, walled = true, refused = false,
})

function Build.tick(entity, dt)
    if entity[Build.laid] ~= "" then return end
    local at = vector.create(0.5, -0.5, 0)
    gg.set_floor(at, "w")
    entity[Build.laid] = gg.floor(at) or "none"
    local beside = vector.create(1.5, -0.5, 0)
    gg.set_floor(beside, "w")
    entity[Build.taken] = gg.set_floor(beside, nil) and gg.floor(beside) == nil
    entity[Build.fits] = gg.fits(at, 2, 2)
    entity[Build.walled] = gg.fits(at, 3, 1)
    entity[Build.refused] = not pcall(gg.set_floor, at, "ab")
end

return Build
"#;

/// A script lays and takes up floors on a tile world, and fits footprints round its walls.
#[test]
fn a_script_lays_floors_and_fits_footprints() {
    use crate::{Tile, TileGen, TileWorld, Transform};

    let dir = Scratch::new("luau-build");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/build.luau", BUILD)]);
    let world = cx.world_mut();
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileWorld::default()
    };
    tiles.set(None::<&TileGen>, [2, 0], '#');
    let tiles = world.spawn((Transform::IDENTITY, tiles));
    world.add_default(tiles, "Build").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(tiles, "Build", name).ok();
    assert_eq!(field("laid"), Some(Value::String("w".into())));
    assert_eq!(field("taken"), Some(Value::Bool(true)));
    assert_eq!(field("fits"), Some(Value::Bool(true)));
    assert_eq!(field("walled"), Some(Value::Bool(false)), "over the wall");
    assert_eq!(field("refused"), Some(Value::Bool(true)));
    let laid = world.get::<TileWorld>(tiles).expect("a tile world");
    assert_eq!(laid.floor([0, 0]), Some('w'));
    assert_eq!(laid.floors.len(), 1);
}

/// Reads the rooms of tiles (1, 1) and (2, 2), the door at (3, 1) and the open tile (5, 5).
const ROOMS: &str = r#"
local Rooms = gg.declare("Rooms", {
    name = "", tiles = 0, same = false, door = false, outdoors = false,
})

function Rooms.tick(entity, dt)
    local name, tiles = gg.room_at(gg.tile_middle(1, 1))
    entity[Rooms.name], entity[Rooms.tiles] = name or "", tiles or 0
    entity[Rooms.same] = gg.room_at(gg.tile_middle(2, 2)) == name
    entity[Rooms.door] = gg.room_at(gg.tile_middle(3, 1)) == nil
    entity[Rooms.outdoors] = gg.room_at(gg.tile_middle(5, 5)) == nil
end

return Rooms
"#;

/// A script reads which room a tile is in, alike for each of its tiles, and no room on a door or
/// outdoors.
#[test]
fn a_script_reads_rooms() {
    use crate::{PathGrid, Tile, TileGen, TileWorld, Transform};

    let dir = Scratch::new("luau-rooms");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/rooms.luau", ROOMS)]);
    let world = cx.world_mut();
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)].into(),
        ..TileWorld::default()
    };
    // A room of 2 by 2 at columns and rows 1 and 2, its door at (3, 1).
    for (x, y) in (0..=3).flat_map(|x| (0..=3).map(move |y| (x, y))) {
        if x == 0 || x == 3 || y == 0 || y == 3 {
            let wall = if [x, y] == [3, 1] { '+' } else { '#' };
            tiles.set(None::<&TileGen>, [x, y], wall);
        }
    }
    let grid = PathGrid {
        doors: "+".into(),
        ..PathGrid::default()
    };
    let tiles = world.spawn((Transform::IDENTITY, tiles, grid));
    world.add_default(tiles, "Rooms").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(tiles, "Rooms", name).ok();
    assert!(matches!(field("name"), Some(Value::String(name)) if !name.is_empty()));
    assert_eq!(field("tiles"), Some(Value::F64(4.0)));
    assert_eq!(field("same"), Some(Value::Bool(true)));
    assert_eq!(field("door"), Some(Value::Bool(true)));
    assert_eq!(field("outdoors"), Some(Value::Bool(true)));
}

/// Warms tile (1, 1) and reads it, reads the room's mean and the gas, and is refused another field.
const WARM: &str = r#"
local Warm = gg.declare("Warm", {
    put = false, warm = 0, mean = 0, tiles = 0, gas = -1, outdoors = false, refused = false,
    wet = 0, fire = -1, unlit = false,
})

function Warm.tick(entity, dt)
    local at = gg.tile_middle(1, 1)
    entity[Warm.put] = gg.add_field("temperature", at, 8)
    entity[Warm.warm] = gg.field_at("temperature", at)
    local mean, tiles = gg.room_field("temperature", gg.tile_middle(2, 2))
    entity[Warm.mean], entity[Warm.tiles] = mean or 0, tiles or 0
    entity[Warm.gas] = gg.field_at("gas", at)
    entity[Warm.outdoors] = gg.room_field("gas", gg.tile_middle(5, 5)) == nil
    entity[Warm.refused] = not pcall(gg.field_at, "heat", at)
    gg.add_field("liquid", gg.tile_middle(2, 2), 0.5)
    entity[Warm.wet] = gg.room_field("liquid", at)
    entity[Warm.fire] = gg.field_at("fire", at)
    entity[Warm.unlit] = not pcall(gg.add_field, "fire", at, 1)
end

return Warm
"#;

/// A script warms a tile of a room and reads it, the room's mean, and the gas, pours liquid and
/// reads the room's, reads a fire, and is refused a field the fields haven't and fire's adding.
#[test]
fn a_script_reads_and_adds_to_fields() {
    use crate::{PathGrid, Tile, TileFields, TileGen, TileWorld, Transform};

    let dir = Scratch::new("luau-fields");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/warm.luau", WARM)]);
    let world = cx.world_mut();
    let mut tiles = TileWorld {
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileWorld::default()
    };
    // A room of 2 by 2 at columns and rows 1 and 2.
    for (x, y) in (0..=3).flat_map(|x| (0..=3).map(move |y| (x, y))) {
        if x == 0 || x == 3 || y == 0 || y == 3 {
            tiles.set(None::<&TileGen>, [x, y], '#');
        }
    }
    let grid = (PathGrid::default(), TileFields::default());
    let tiles = world.spawn((Transform::IDENTITY, tiles, grid.0, grid.1));
    world.add_default(tiles, "Warm").expect("added");
    host.run(cx.world_mut());
    let world = cx.world();
    let field = |name| world.get_field(tiles, "Warm", name).ok();
    assert_eq!(field("put"), Some(Value::Bool(true)));
    assert_eq!(field("warm"), Some(Value::F64(28.0)));
    assert_eq!(
        field("mean"),
        Some(Value::F64(22.0)),
        "8 degrees over 4 tiles"
    );
    assert_eq!(field("tiles"), Some(Value::F64(4.0)));
    assert_eq!(field("gas"), Some(Value::F64(0.0)));
    assert_eq!(field("outdoors"), Some(Value::Bool(true)));
    assert_eq!(field("refused"), Some(Value::Bool(true)));
    assert_eq!(
        field("wet"),
        Some(Value::F64(0.125)),
        "half a level over 4 tiles"
    );
    assert_eq!(field("fire"), Some(Value::F64(0.0)));
    assert_eq!(field("unlit"), Some(Value::Bool(true)));
}

/// Starts its entity's tweens at its first tick, and counts the tweens refused.
///
/// The tweens are scale, eased in; its own size, looping after a wait; and rotation. The refused
/// ones are a scale to a number, a nonexistent curve or option, and negative seconds.
const PULSE: &str = r#"
local Transform = gg.component("Transform")
local Pulse = gg.declare("Pulse", { started = false, size = 1, refused = 0 })

function Pulse.tick(entity, dt)
    if entity[Pulse.started] then
        return
    end
    entity[Pulse.started] = true
    gg.tween(entity, Transform.scale, vector.create(2, 2, 2), 0.5, { curve = "Quad", ease = "In" })
    gg.tween(entity, Pulse.size, 3, 1, { playback = "Loop", delay = 0.25 })
    gg.tween(entity, Transform.rotation, gg.quat.from_rotation_y(math.pi / 2), 1)
    local one = vector.create(1, 1, 1)
    local refusals = {
        function() gg.tween(entity, Transform.scale, 2, 1) end,
        function() gg.tween(entity, Transform.scale, one, 1, { curve = "Wobbly" }) end,
        function() gg.tween(entity, Transform.scale, one, 1, { speed = 2 }) end,
        function() gg.tween(entity, Transform.scale, one, -1) end,
    }
    for _, refusal in refusals do
        if not pcall(refusal) then
            entity[Pulse.refused] += 1
        end
    end
end

return Pulse
"#;

/// A script's tween in a world no layer steps the animation of warns `script.unanimated` once, a
/// pass after it starts. Where a layer steps it, after the scripts as a game does, nothing warns.
#[test]
fn a_tween_in_a_world_whose_animation_no_layer_steps_warns_once() {
    use crate::{Transform, step_animation};

    for steps in [false, true] {
        let dir = Scratch::new(&format!("luau-unanimated-{steps}"));
        let (mut cx, mut host) = loaded(&dir, &[("scripts/pulse.luau", PULSE)]);
        let world = cx.world_mut();
        for _ in 0..2 {
            let pulsing = world.spawn(Transform::IDENTITY);
            world.add_default(pulsing, "Pulse").expect("added");
        }
        let logged = crate::testing::logged();
        for _ in 0..4 {
            host.run(cx.world_mut());
            if steps {
                step_animation(cx.world_mut());
            }
        }
        let codes = logged.codes.try_iter();
        let warned = codes.filter(|code| code == "script.unanimated").count();
        assert_eq!(warned, usize::from(!steps), "stepped: {steps}");
    }
}

/// A script tweens its entity's fields, Rust's and its own, from their values, with the curve,
/// ease, playback and wait it names, like code does. A tween it can't start is refused where asked,
/// starting nothing.
#[test]
fn a_script_tweens_its_entity_s_fields() {
    use crate::{Transform, Tweens, step_animation};

    let dir = Scratch::new("luau-tweens");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/pulse.luau", PULSE)]);
    let world = cx.world_mut();
    let pulsing = world.spawn(Transform::IDENTITY);
    world.add_default(pulsing, "Pulse").expect("added");
    let mut run = |world: &mut World, ticks: usize| {
        for _ in 0..ticks {
            host.run(world);
            step_animation(world);
        }
    };
    run(cx.world_mut(), 16);
    let world = cx.world();
    let field = |name| world.get_field(pulsing, "Pulse", name).expect("a field");
    assert_eq!(field("refused"), Value::F64(4.0));
    let tweens = &world.get::<Tweens>(pulsing).expect("tweens").0;
    assert_eq!(tweens.len(), 3, "{tweens:?}");
    let transform = *world.get::<Transform>(pulsing).expect("placed");
    // A quarter second is half the scale's duration, eased in: a quarter of the way.
    assert_eq!(transform.scale, Vec3::splat(1.25));
    assert_eq!(field("size"), Value::F64(1.0), "waiting");
    run(cx.world_mut(), 16);
    let world = cx.world();
    let field = |name| world.get_field(pulsing, "Pulse", name).expect("a field");
    let transform = *world.get::<Transform>(pulsing).expect("placed");
    assert_eq!(transform.scale, Vec3::splat(2.0));
    assert_eq!(field("size"), Value::F64(1.5));
    let eighth = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
    assert!(transform.rotation.angle_between(eighth) < 1e-3);
    let tweens = &world.get::<Tweens>(pulsing).expect("tweens").0;
    assert_eq!(tweens.len(), 2, "the scale's ended");
}

/// Sets its entity's state machine's speed to its own each tick, and at its first tick pulls a
/// trigger and sets a bool. Counts the refusals: a missing parameter, a number for a bool, a
/// string.
const PACE: &str = r#"
local Pace = gg.declare("Pace", { speed = 2.5, started = false, refused = 0 })

function Pace.tick(entity, dt)
    gg.set_param(entity, "speed", entity[Pace.speed])
    if entity[Pace.started] then
        return
    end
    entity[Pace.started] = true
    gg.set_param(entity, "pounce", true)
    gg.set_param(entity, "grounded", false)
    local refusals = {
        function() gg.set_param(entity, "height", 1) end,
        function() gg.set_param(entity, "grounded", 1) end,
        function() gg.set_param(entity, "jump", "high") end,
    }
    for _, refusal in refusals do
        if not pcall(refusal) then
            entity[Pace.refused] += 1
        end
    end
end

return Pace
"#;

/// A script sets its entity's state machine's parameters like code does (a float by a number, a
/// trigger or bool by a boolean). A parameter it can't set is refused where asked.
#[test]
fn a_script_sets_its_entity_s_state_machine_s_parameters() {
    use crate::{AnimationParam, AnimationStates, ParamValue};

    let dir = Scratch::new("luau-params");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/pace.luau", PACE)]);
    let world = cx.world_mut();
    let param = |name: &str, value| AnimationParam {
        name: name.to_owned(),
        value,
    };
    let machine = AnimationStates {
        params: vec![
            param("speed", ParamValue::Float(0.0)),
            param("pounce", ParamValue::Trigger(false)),
            param("grounded", ParamValue::Bool(true)),
        ],
        ..AnimationStates::default()
    };
    let pacing = world.spawn(machine);
    world.add_default(pacing, "Pace").expect("added");
    host.run(world);
    let machine = world.get::<AnimationStates>(pacing).expect("its machine");
    assert_eq!(machine.param("speed"), Some(ParamValue::Float(2.5)));
    assert_eq!(machine.param("pounce"), Some(ParamValue::Trigger(true)));
    assert_eq!(machine.param("grounded"), Some(ParamValue::Bool(false)));
    let refused = world.get_field(pacing, "Pace", "refused");
    assert_eq!(refused.expect("a field"), Value::F64(3.0));
    // A call refused for its value keeps no name. Names of calls past the checks are kept,
    // including the missing parameter's.
    let host = host.host.borrow();
    assert_eq!(
        host.shared.kept(),
        ["grounded", "height", "pounce", "speed"]
    );
}

/// Sets 1100 parameters of its entity's state machine at its first tick, each by its own name.
/// That is more names than a VM keeps.
const MANY: &str = r#"
local Many = gg.declare("Many", { done = false })

function Many.tick(entity, dt)
    if entity[Many.done] then
        return
    end
    entity[Many.done] = true
    for i = 1, 1100 do
        gg.set_param(entity, "p" .. i, i)
    end
end

return Many
"#;

/// Names past the most a VM keeps set their parameters too. The first past them warns
/// `script.names`, once. A reload lets the names kept go.
#[test]
fn names_past_those_a_vm_keeps_set_their_parameters_too() {
    use crate::{AnimationParam, AnimationStates, ParamValue};

    let dir = Scratch::new("luau-many-params");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/many.luau", MANY)]);
    let logged = crate::testing::logged();
    let world = cx.world_mut();
    let params = (1..=1100).map(|i| AnimationParam {
        name: format!("p{i}"),
        value: ParamValue::Float(0.0),
    });
    let machine = AnimationStates {
        params: params.collect(),
        ..AnimationStates::default()
    };
    let many = world.spawn(machine);
    world.add_default(many, "Many").expect("added");
    host.run(world);
    let machine = world.get::<AnimationStates>(many).expect("its machine");
    for i in 1..=1100 {
        let set = machine.param(&format!("p{i}"));
        assert_eq!(set, Some(ParamValue::Float(i as f32)), "p{i}");
    }
    assert_eq!(host.host.borrow().shared.names.borrow().len(), NAMES);
    let warned = logged
        .codes
        .try_iter()
        .filter(|code| code == "script.names");
    assert_eq!(warned.count(), 1);
    let path = dir.0.join("scripts/many.luau");
    host.load(&mut cx, &path).expect("loads again");
    assert!(host.host.borrow().shared.names.borrow().is_empty());
}

/// Keeps what `tostring` and `string.format`'s `%*` write of a table, function, thread, buffer
/// and a table with `__tostring`, as defaults of its own.
const SHOWN: &str = r#"
local mine = setmetatable({}, { __tostring = function() return "mine" end })
return gg.declare("Shown", {
    named = tostring({}) == "table" and tostring(print) == "function"
        and tostring(coroutine.create(function() end)) == "thread"
        and tostring(buffer.create(1)) == "buffer",
    formatted = string.format("%* %* %*", {}, print, 1) == "table function 1"
        and ("%*"):format(buffer.create(1)) == "buffer",
    metamethod = tostring(mine) .. string.format("%*", mine) == "minemine",
    entity = tostring(gg.entity) == "gg.entity",
})
"#;

/// A script's `tostring` and `string.format`'s `%*` write a table, function, thread or buffer by
/// type name, so every run and peer agrees. Luau writes an address instead. A table with
/// `__tostring` and an entity write like Luau's do.
#[test]
fn tostring_writes_what_holds_an_address_by_its_type_alone() {
    let dir = Scratch::new("luau-tostring");
    let (cx, _host) = loaded(&dir, &[("scripts/shown.luau", SHOWN)]);
    let world = cx.world();
    assert_eq!(default(world, "Shown", "named"), Some(Value::Bool(true)));
    assert_eq!(
        default(world, "Shown", "formatted"),
        Some(Value::Bool(true))
    );
    assert_eq!(
        default(world, "Shown", "metamethod"),
        Some(Value::Bool(true))
    );
    assert_eq!(default(world, "Shown", "entity"), Some(Value::Bool(true)));
}

/// Userdata that names its type by `__type`.
struct Typed;

impl mlua::UserData for Typed {
    fn add_fields<F: mlua::UserDataFields<Self>>(fields: &mut F) {
        fields.add_meta_field("__type", "Typed");
    }
}

/// Userdata that writes itself by `__tostring`.
struct Shown;

impl mlua::UserData for Shown {
    fn add_methods<M: mlua::UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(mlua::MetaMethod::ToString, |_, _, ()| Ok("shown"));
    }
}

/// `tostring` and `string.format`'s `%*` write userdata as Luau's `tostring` does: by its
/// `__tostring`, else its `__type`.
#[test]
fn userdata_is_written_by_its_tostring_or_its_type() {
    let lua = Host::vm(true).expect("Luau starts");
    let tostring: Function = lua.globals().get("tostring").expect("tostring");
    let string: Table = lua.globals().get("string").expect("string");
    let format: Function = string.get("format").expect("format");
    let [typed, shown] = [
        lua.create_userdata(Typed).expect("userdata"),
        lua.create_userdata(Shown).expect("userdata"),
    ];
    for (data, written) in [(typed, "Typed"), (shown, "shown")] {
        let text: String = tostring.call(&data).expect("written");
        assert_eq!(text, written);
        let text: String = format.call(("%*", &data)).expect("formatted");
        assert_eq!(text, written);
    }
}

/// A printed line past [`PRINTED`] bytes is cut there, at a character's start, saying so and how
/// long it was. A shorter one prints whole.
#[test]
fn a_printed_line_is_cut_at_a_few_kilobytes() {
    let lua = Host::vm(true).expect("Luau starts");
    let tostring: Function = lua.globals().get("tostring").expect("tostring");
    let printed = |values: &[Lua_]| printed(&lua, &tostring, values).expect("printed");
    let long = lua.create_string("é".repeat(PRINTED)).expect("a string");
    let values = [Lua_::Number(1.5), Lua_::String(long)];
    let line = printed(&values);
    let whole = 4 + PRINTED * 2;
    let cut = format!(" [cut at {PRINTED} bytes of {whole}]");
    assert!(line.ends_with(&cut), "{}", &line[line.len() - 64..]);
    assert!(line.starts_with("1.5\té"));
    assert!(line.len() <= PRINTED + cut.len());
    let table = Lua_::Table(lua.create_table().expect("a table"));
    let short = [Lua_::Number(0.25), table, Lua_::LightUserData(handle(0))];
    assert_eq!(printed(&short), "0.25\ttable\tgg.entity");
}

/// Declares a component of two fields, whose handles a VM makes on load.
const PAIR: &str = "return gg.declare(\"Pair\", { a = 0, b = 0 })\n";

/// Iterates a table keyed by the handles of `Mover`'s fields, keeping the order found as a
/// default of its own.
const ORDER: &str = r#"
local Mover = gg.component("Mover")
local keys = {
    [Mover.angle] = 1, [Mover.speed] = 2, [Mover.steps] = 3, [Mover.on] = 4, [Mover.at] = 5,
    [Mover.turn] = 6, [Mover.target] = 7,
}
local order = 0
for _, n in pairs(keys) do
    order = order * 10 + n
end
return gg.declare("Order", { order = order })
"#;

/// A component's field handles are the same in every VM, at any handles it made before.
///
/// A lockstep host's VM has loaded and reloaded scripts, while its joiner's VM starts afresh. A
/// table keyed by the handles iterates alike.
#[test]
fn the_handles_of_fields_are_the_same_whatever_a_vm_made_before() {
    let order = |name: &str, scripts: &[(&str, &str)]| {
        let dir = Scratch::new(name);
        let (cx, _host) = loaded(&dir, scripts);
        default(cx.world(), "Order", "order")
    };
    let afresh = order("luau-handles-afresh", &[("scripts/order.luau", ORDER)]);
    let after = order(
        "luau-handles-after",
        &[("scripts/pair.luau", PAIR), ("scripts/order.luau", ORDER)],
    );
    assert!(afresh.is_some());
    assert_eq!(afresh, after);
}

/// Keeps count of `Life`'s hooks, on one entity.
const TALLY: &str = "return gg.declare(\"Tally\", {\n\
        starts = 0, ends = 0, worth = 0, at = vector.create(0, 0, 0), alive = true,\n\
    })\n";

/// Counts its `added` and `removed` on the tally, with what `removed` is given, and its entity's
/// ticks in the mover's steps.
const LIFE: &str = r#"
local Mover = gg.component("Mover")
local Tally = gg.component("Tally")
local Life = gg.declare("Life", { worth = 3 })

local function tally()
    return gg.each("Tally")[1]
end

function Life.added(entity)
    local tally = tally()
    tally[Tally.starts] = tally[Tally.starts] + 1
    entity[Mover.steps] = entity[Mover.steps] + 100
end

function Life.removed(entity, last)
    local tally = tally()
    tally[Tally.ends] = tally[Tally.ends] + 1
    tally[Tally.worth] = tally[Tally.worth] + last[Life.worth]
    tally[Tally.at] = last.position
    tally[Tally.alive] = gg.alive(entity)
end

function Life.tick(entity, dt)
    entity[Mover.steps] = entity[Mover.steps] + 1
end

return Life
"#;

/// Runs `text` in `host`'s VM with `args` and `world` lent, as a tick does.
pub(super) fn called<R: mlua::FromLuaMulti>(
    host: &mut Host,
    world: &mut World,
    text: &str,
    args: impl mlua::IntoLuaMulti,
) -> mlua::Result<R> {
    called_within(host, world, text, args, BUDGET)
}

/// Runs `text` as [`called`] does, within `budget` interrupts.
pub(super) fn called_within<R: mlua::FromLuaMulti>(
    host: &mut Host,
    world: &mut World,
    text: &str,
    args: impl mlua::IntoLuaMulti,
    budget: u32,
) -> mlua::Result<R> {
    let Host { lua, shared, .. } = host;
    super::host::lent(shared, world, || {
        shared.budget.set(budget);
        shared.turns.set(budget);
        if let Some(held) = &shared.held {
            held.spawns.set(SPAWNS);
        }
        shared.room.start();
        lua.load(text).call(args)
    })
}

/// The code of the engine's error `ran` failed with, if any, read from its text as a script gets
/// it (`path:line: [code] message`).
pub(super) fn code_of<R>(ran: &mlua::Result<R>) -> Option<&'static str> {
    thread_local! {
        /// Each code read, kept for the thread's tests to compare.
        static CODES: RefCell<HashSet<&'static str>> = RefCell::default();
    }
    let text = ran.as_ref().err()?.to_string();
    let code = super::code_in(&text)?;
    let kept = CODES.with_borrow(|codes| codes.get(code).copied());
    Some(kept.unwrap_or_else(|| {
        let code: &'static str = Box::leak(code.into());
        CODES.with_borrow_mut(|codes| codes.insert(code));
        code
    }))
}

/// The mistakes scripts make most fail with the engine's codes, and a misspelt field names the
/// type's fields.
#[test]
fn common_script_mistakes_fail_with_codes() {
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mover = world.spawn(Mover::new());
    let mut host = Host::new(None).expect("Luau starts");
    let mover = handle(mover.to_bits());
    let mut tried = |text: &str| {
        let text = format!("local M = gg.component(\"Mover\")\n{text}");
        let globals = host.lua.globals();
        globals.raw_set("mover", mover).expect("a global");
        let ran = called::<Lua_>(&mut host, &mut world, &text, ());
        let message = ran.as_ref().err().map(ToString::to_string);
        (code_of(&ran), message.unwrap_or_default())
    };
    let (code, message) = tried("return M.sped");
    assert_eq!(code, Some("reflect.no_field"));
    assert!(message.contains("`Mover` has no field `sped`"), "{message}");
    assert!(message.contains("`speed`"), "names the fields: {message}");
    let (code, message) = tried("return M.path");
    assert_eq!(code, Some("reflect.no_field"));
    assert!(message.contains("scripts don't reach"), "{message}");
    let refusals = [
        ("return mover.speed", "script.bad_argument"),
        ("return mover[1]", "script.bad_argument"),
        ("return M[1]", "reflect.no_field"),
        ("return M.speed[M.speed]", "reflect.wrong_kind"),
        ("return gg.component(\"Nope\")", "reflect.unknown_type"),
        (
            "gg.tween(mover, M.speed, 1, \"long\")",
            "script.bad_argument",
        ),
        (
            "gg.tween(mover, M.speed, vector.one, 1)",
            "script.bad_argument",
        ),
        ("gg.tween(mover, M.on, true, 1)", "script.bad_argument"),
        ("gg.tween(mover, M.speed, 1, 1, 2)", "script.bad_argument"),
        (
            "gg.tween(mover, M.speed, 1, 1, { speed = 2 })",
            "script.bad_option",
        ),
        (
            "gg.tween(mover, M.speed, 1, 1, { curve = 2 })",
            "script.bad_option",
        ),
        (
            "gg.tween(mover, M.speed, 1, 1, { curve = \"Wobbly\" })",
            "script.bad_option",
        ),
        (
            "gg.tween(mover, M.speed, 1, 1, { [1] = 2 })",
            "script.bad_option",
        ),
    ];
    for (text, expected) in refusals {
        let (code, message) = tried(text);
        assert_eq!(code, Some(expected), "{text}: {message}");
    }
}

/// A script's `pcall` gets an engine call's error as a Luau string, `path:line: [code] message`:
/// the line that called, then the engine's code, without a traceback. mlua's errors reading an
/// argument are `script.bad_argument`. So on a game's VM and on a grantless mod's.
///
/// Where the engine raised mlua's errors, a script got userdata.
#[test]
fn a_script_gets_an_engine_call_s_error_as_a_string_with_its_code() {
    // Each call, and its code on a game's VM and on a grantless mod's.
    let calls = [
        (
            "gg.component(\"Nope\")",
            "reflect.unknown_type",
            "mod.ungranted",
        ),
        ("gg.despawn(gone)", "ecs.no_entity", "mod.ungranted"),
        ("mover[1] = 2", "script.bad_argument", "script.bad_argument"),
        (
            "gg.srgb(\"red\")",
            "script.bad_argument",
            "script.bad_argument",
        ),
        (
            "math.sin(\"x\")",
            "script.bad_argument",
            "script.bad_argument",
        ),
        (
            "gg.quat.mul(1, 2)",
            "script.bad_argument",
            "script.bad_argument",
        ),
    ];
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mover = handle(world.spawn(Mover::new()).to_bits());
    let gone = world.spawn(());
    world.despawn(gone).expect("alive");
    let gone = handle(gone.to_bits());
    let grantless = Held::new("grantless".to_owned(), crate::grant::Grant::default());
    let hosts = [
        (false, Host::new(None)),
        (true, Host::new(Some((grantless, 1 << 26)))),
    ];
    for (held, host) in hosts {
        let mut host = host.expect("Luau starts");
        let globals = host.lua.globals();
        globals.raw_set("mover", mover).expect("a global");
        globals.raw_set("gone", gone).expect("a global");
        for (call, game, held_code) in calls {
            let code = if held { held_code } else { game };
            let text = format!(
                "local ok, error = pcall(function()\n\
                 {call}\n\
                 end)\n\
                 return ok, type(error), tostring(error)"
            );
            let ran = called::<(bool, String, String)>(&mut host, &mut world, &text, ());
            let (ok, kind, message) = ran.unwrap_or_else(|error| panic!("{call}: {error}"));
            assert!(!ok, "{call} failed");
            assert_eq!(kind, "string", "{call}: {message}");
            assert_eq!(code_in(&message), Some(code), "{call}: {message}");
            assert!(message.contains(&format!(":2: [{code}] ")), "{message}");
            assert!(!message.contains("traceback"), "{message}");
        }
    }
}

/// Every Rust function a script reaches raises its errors as strings: each function of `gg`, its
/// tables and `math`, `print`, `tostring` and `require`, an entity's metamethods, a table of
/// handles' `__index`, and the setters `gg.ui.of` makes, each given arguments of every kind wrong.
/// A VM holding one that raises mlua's errors doesn't start.
///
/// The engine keeps mlua's errors back by passing on two of mlua's `#[doc(hidden)]` methods, as of
/// the 0.12.2 the workspace pins: `FromLuaMulti::from_stack_args` and
/// `IntoLuaMulti::push_into_stack_multi`. An upgrade of mlua that changes them, or that fails
/// elsewhere in its function, lets its errors escape as userdata, which this finds.
#[test]
fn every_engine_function_raises_its_errors_as_strings() {
    let text = r#"
        local Mover = gg.component("Mover")
        local tried, failed, escaped = 0, 0, {}
        local function try(name, f, ...)
            tried += 1
            local ok, error = pcall(f, ...)
            if not ok then
                failed += 1
                if type(error) ~= "string" then
                    table.insert(escaped, name)
                end
            end
        end
        local wrong = {
            {},
            { {}, {}, {}, {}, {}, {} },
            { "x", "x", "x", "x", "x", "x" },
            { 0 / 0, true, vector.zero, -1, "x", {} },
            { mover, mover, mover, mover },
        }
        local seen = {}
        local function sweep(prefix, functions)
            local names = {}
            for name in functions do
                table.insert(names, name)
            end
            table.sort(names)
            for _, name in names do
                local value = functions[name]
                if type(value) == "function" then
                    for _, args in wrong do
                        try(prefix .. name, value, table.unpack(args, 1, 6))
                    end
                elseif type(value) == "table" and not seen[value] then
                    seen[value] = true
                    sweep(prefix .. name .. ".", value)
                end
            end
        end
        sweep("gg.", gg)
        sweep("math.", math)
        if ui_of then
            sweep("gg.ui.of(1).", gg.ui.of(1))
        end
        for _, f in { print, tostring, require or print } do
            for _, args in wrong do
                try("global", f, table.unpack(args, 1, 6))
            end
        end
        try("entity read", function() return mover.speed end)
        try("entity write", function() mover[Mover.speed] = "fast" end)
        try("entity text", function() return tostring(Mover.speed) end)
        try("handles", function() return Mover.nope end)
        try("handles' key", function() return Mover[1] end)
        return tried, failed, table.concat(escaped, ", ")
    "#;
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mover = handle(world.spawn(Mover::new()).to_bits());
    let reader = Held::new("reader".to_owned(), crate::grant::Grant::all());
    let hosts = [
        ("a game's", true, Host::new(None)),
        ("a mod's", false, Host::new(Some((reader, 1 << 26)))),
    ];
    for (whose, ui, host) in hosts {
        let mut host = host.expect("Luau starts");
        let globals = host.lua.globals();
        globals.raw_set("mover", mover).expect("a global");
        globals.raw_set("ui_of", ui).expect("a global");
        // Each error the sweep catches costs 1,400 interrupts, and more for the C calls it unwinds
        // (ggcharge.h's `GG_CAUGHT_INTERRUPTS`), so its hundreds pass one call's budget.
        let ran = called_within::<(u32, u32, String)>(&mut host, &mut world, text, (), 16 * BUDGET);
        let (tried, failed, escaped) = ran.unwrap_or_else(|error| panic!("{whose}: {error}"));
        assert!(
            escaped.is_empty(),
            "{whose}: these raised mlua's errors: {escaped}"
        );
        assert!(
            tried > 500 && failed > 400,
            "{whose}: {failed} of {tried} failed"
        );
    }
    // A VM holding a function of mlua's own.
    let lua = Host::vm(true).expect("Luau starts");
    let own = lua.create_function(|_, ()| Ok(())).expect("made");
    lua.globals().raw_set("own", own).expect("a global");
    let entities = lua.create_table().expect("a table");
    let refused = super::hooks::check_raising(&lua, &entities).expect_err("refused");
    assert!(refused.to_string().contains("`own`"), "{refused}");
}

/// A script that keeps the engine's errors keeps them in its VM's memory, which the VM's limit
/// holds: each error kept costs its VM at least its text, and keeping more fails as the memory
/// runs out. Each error here lists the world's 40 types.
///
/// Where the engine raised mlua's errors, each kept its message and a traceback on the Rust heap,
/// outside the VM's limit: 1 MiB of VM kept 1,901 errors of 2.4 KB, 4.6 MB.
#[test]
fn engine_errors_a_script_keeps_count_against_its_vm_s_memory() {
    let mut host = Host::new(None).expect("Luau starts");
    host.limit_memory(1 << 20);
    let mut world = World::default();
    for at in 0..40 {
        let name = format!("T{at:059}");
        world
            .declare(&name, "A test's.", Vec::new())
            .expect("declared");
    }
    let text = "local kept, first = {}, 0\n\
        local ok = pcall(function()\n\
            for i = 1, 1000000 do\n\
                local _, error = pcall(gg.component, \"Nope\" .. i)\n\
                if i == 1 then first = #tostring(error) end\n\
                kept[i] = error\n\
            end\n\
        end)\n\
        return #kept, first, ok, type(kept[1])";
    let ran = called::<(usize, usize, bool, String)>(&mut host, &mut world, text, ());
    let (kept, first, ok, kind) = ran.expect("ran");
    assert!(!ok, "keeping {kept} errors fits");
    assert!(
        kept * first <= 1 << 20,
        "{kept} errors of {first} bytes kept"
    );
    assert_eq!(kind, "string");
}

/// An engine call failing with a script's long error keeps none of its text's room outside the VM
/// once raised.
///
/// Here `tostring`'s `__tostring` raises 4 MB. Kept until the next error, the room held 4 MB on the
/// Rust heap.
#[test]
fn an_engine_error_keeps_no_room_for_its_text_once_raised() {
    let mut host = Host::new(None).expect("Luau starts");
    let mut world = World::default();
    let text = "local long = { __tostring = function() error(string.rep(\"x\", 4000000), 0) end }\n\
        local ok, error = pcall(tostring, setmetatable({}, long))\n\
        return ok, #error";
    let ran = called::<(bool, usize)>(&mut host, &mut world, text, ());
    let (ok, len) = ran.expect("ran");
    assert!(!ok && len >= 4_000_000, "{ok} {len}");
    let room = super::hooks::raised_room();
    assert!(room <= 4 << 10, "{room} bytes of room kept");
}

/// A type's tables of handles share one list of its names in a VM, so a table keeps no copy of
/// them. The VM's memory limit holds less by what its handles keep for as long as it lives.
///
/// The type has 4 fields of 64 KiB names. Where each table copied the names, 16 tables of it kept
/// 4 MiB outside the VM, uncounted, and its limit stayed.
#[test]
fn tables_of_a_type_s_handles_share_its_names() {
    let long = |at: usize| format!("f{at}{}", "x".repeat(1 << 16));
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let mut world = World::default();
    let fields = (0..4).map(|at| number(long(at))).collect();
    world
        .declare("Long", "A test's.", fields)
        .expect("declared");
    let mut host = Host::new(None).expect("Luau starts");
    let limit = |host: &Host| {
        let limit = host.lua.set_memory_limit(1 << 30).expect("a limit");
        host.lua.set_memory_limit(limit).expect("a limit");
        limit
    };
    let made_with = limit(&host);
    let first = called::<()>(&mut host, &mut world, "first = gg.component(\"Long\")", ());
    first.expect("reached");
    let lowered = made_with - limit(&host);
    assert!(lowered >= 4 << 16, "lowered by {lowered} bytes");
    let used = host.lua.used_memory();
    let text = "kept = {}\nfor i = 1, 16 do kept[i] = gg.component(\"Long\") end";
    let (bytes, ran) = crate::allocations::bytes(|| called::<()>(&mut host, &mut world, text, ()));
    ran.expect("reached");
    let grown = host.lua.used_memory().saturating_sub(used) as u64;
    assert!(
        bytes.saturating_sub(grown) < 64 << 10,
        "{bytes} bytes allocated, {grown} of them the VM's"
    );
    assert_eq!(limit(&host), made_with - lowered, "no handle made");
    let named = host.shared.named.borrow();
    assert_eq!(named.len(), 1);
    let list = named.values().next().expect("one list");
    assert_eq!(
        std::sync::Arc::strong_count(list),
        2,
        "one list, one shared metatable"
    );
}

/// A table of handles that fails for want of memory still counts the handles it made, so the
/// VM's limit holds as little as where the table was made whole.
///
/// Here the VM can't make the first field's 256 KiB name, after its handle was made. Uncounted, the
/// handle kept that name outside the VM for good, as later tables of the type find it made.
#[test]
fn handles_made_before_a_table_fails_count_against_the_vm_s_memory() {
    let long = |at: usize| format!("f{at}{}", "x".repeat(1 << 18));
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let mut world = World::default();
    let fields = (0..4).map(|at| number(long(at))).collect();
    world
        .declare("Long", "A test's.", fields)
        .expect("declared");
    let made = "assert(gg.component(\"Long\"))";
    let mut whole = Host::new(None).expect("Luau starts");
    called::<()>(&mut whole, &mut world, made, ()).expect("made");
    let mut failed = Host::new(None).expect("Luau starts");
    called::<()>(&mut failed, &mut world, "component = gg.component", ()).expect("ran");
    failed.limit_memory(1 << 30);
    let outside = failed.shared.outside.get();
    let tight = failed.lua.used_memory() + outside + (128 << 10);
    failed.limit_memory(tight);
    let text = "return pcall(component, \"Long\")";
    let (ok, _): (bool, Lua_) = called(&mut failed, &mut world, text, ()).expect("ran");
    assert!(!ok, "made within 128 KiB");
    failed.limit_memory(1 << 30);
    called::<()>(&mut failed, &mut world, made, ()).expect("made");
    let counted = |host: &Host| host.shared.outside.get();
    assert_eq!(counted(&failed), counted(&whole));
}

/// A script's component's table reads a hook not yet assigned as nil, and a field it lacks as an
/// error naming its fields.
#[test]
fn a_script_s_own_table_names_its_fields_where_one_is_misspelt() {
    let text = "local Own = gg.declare(\"Own\", { speed = 1 })\n\
                assert(Own.tick == nil and Own.removed == nil)\n\
                local _ = Own.sped\n\
                return Own";
    let refused = refused("own-misspelt", text);
    assert_eq!(refused.code(), "script.bad");
    let message = refused.to_string();
    let named = "`Own` has no field `sped`; its fields are `speed`";
    assert!(message.contains(named), "{message}");
}

/// A rider leaves an entity that loses what it rides on, running `removed`, so its tick never
/// reads a component that isn't there.
#[test]
fn a_rider_leaves_an_entity_that_loses_what_it_rides_on() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("luau-on-off");
    let rider = "local Mover = gg.component(\"Mover\")\n\
            local Rider = gg.declare(\"Rider\", {}, { on = \"Mover\" })\n\
            function Rider.tick(entity, dt)\n\
                entity[Mover.steps] = entity[Mover.steps] + 1\n\
            end\n\
            function Rider.removed(entity, last)\n\
                gg.despawn(entity)\n\
            end\n\
            return Rider\n";
    let (mut cx, mut host) = loaded(&dir, &[("scripts/rider.luau", rider)]);
    let [kept, stripped] = [(); 2].map(|()| cx.world_mut().spawn(Mover::new()));
    host.run(cx.world_mut());
    let world = cx.world_mut();
    world.remove_named(stripped, "Mover").expect("had one");
    host.run(cx.world_mut());
    let world = cx.world();
    assert!(!world.contains(stripped), "its rider's `removed` ran");
    assert_eq!(world.get::<Mover>(kept).expect("a mover").steps, 2);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "script.error"),
        "{codes:?}"
    );
}

/// Keeps what its mod receives, and whether `last` says where an entity was as its `Seen` left.
const SPY: &str = r#"
local Seen = gg.declare("Seen", { got = 0, placed = 0 })

function Seen.received(entity, name, event)
    entity[Seen.got] = entity[Seen.got] + 1
end

function Seen.removed(entity, last)
    for _, other in gg.each("Seen") do
        other[Seen.placed] = if last.position == nil then -1 else 1
    end
end

return Seen
"#;

/// A mod's script receives events only if its mod may read the whole world. Its `last` says where
/// an entity was only if its mod may read `Transform`.
#[test]
fn a_mod_receives_events_and_where_entities_were_only_as_its_grant_lets_it() {
    use crate::Transform;
    use crate::grant::Grant;

    let cases: [(&[&str], f64, f64); 3] = [
        (&["read"], 1.0, 1.0),
        (&["read:Transform"], 0.0, 1.0),
        (&["read:Name"], 0.0, -1.0),
    ];
    for (capabilities, got, placed) in cases {
        let mut world = World::default();
        let grant = Grant::parse(capabilities).expect("a grant");
        let held = Held::new("spy".to_owned(), grant);
        let mut host = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        let path = "mods/spy/spy.luau";
        host.load(&mut world, path, SPY.to_owned()).expect("loads");
        let [ledger, gone] = [(); 2].map(|()| world.spawn(Transform::IDENTITY));
        for entity in [ledger, gone] {
            world.add_default(entity, "Seen").expect("added");
        }
        world.take_player_input(&mut Vec::new());
        host.run(&mut world);
        let ping = Value::Struct(Vec::new());
        world.send_value(ledger, "Ping", ping).expect("sent");
        world.remove_named(gone, "Seen").expect("had one");
        for _ in 0..2 {
            world.take_player_input(&mut Vec::new());
            host.run(&mut world);
        }
        let field = |name| world.get_field(ledger, "Seen", name).expect("a field");
        assert_eq!(field("got"), Value::F64(got), "{capabilities:?}");
        assert_eq!(field("placed"), Value::F64(placed), "{capabilities:?}");
    }
}

/// Changes the scene to the level at its entity's second tick.
const RULES: &str = r#"
local Rules = gg.declare("Rules", { ticks = 0 })

function Rules.tick(entity, dt)
    entity[Rules.ticks] = entity[Rules.ticks] + 1
    if entity[Rules.ticks] == 2 then
        gg.change_scene("scenes/level.ron")
    end
end

return Rules
"#;

/// A layer that runs `scripts/rules.luau`, and spawns an entity with `Rules` as it attaches.
#[derive(Default)]
struct Ruled(Option<Scripts>);

impl crate::Layer for Ruled {
    fn attach(&mut self, cx: &mut Context) {
        let root = cx.project.root.clone().expect("a root");
        let mut scripts = Scripts::new().expect("Luau starts");
        scripts
            .load(cx, root.join("scripts/rules.luau"))
            .expect("loads");
        let ruled = cx.world_mut().spawn(());
        cx.world_mut().add_default(ruled, "Rules").expect("added");
        self.0 = Some(scripts);
    }

    fn ticks(&mut self) -> Option<crate::Ticks> {
        let mut scripts = self.0.take().expect("attached");
        Some(crate::Ticks::each(move |world, _| scripts.run(world)))
    }
}

/// A script changes the scene as its layer's tick returns, like Rust's `World::change_scene`. A
/// chunk can't, a mod needs `write` of the whole world, and the scene is a string.
#[test]
fn a_script_changes_the_scene_as_its_tick_returns() {
    use crate::grant::Grant;

    let dir = Scratch::new("luau-change-scene");
    let root = dir.0.join("game");
    for folder in ["scripts", "scenes"] {
        fs::create_dir_all(root.join(folder)).expect("a directory");
    }
    fs::write(root.join("scripts/rules.luau"), RULES).expect("written");
    let level = "(\n    entities: {\n        \"0000000000000001\": (\n            \
                 Name: (\"Level\"),\n        ),\n    },\n)\n";
    fs::write(root.join("scenes/level.ron"), level).expect("written");
    let mut app = crate::App::new("Ruled").root(&root).layer(Ruled::default());
    let mut cx = Context::seeded(1).root(root.clone());
    app.stack.attach(&mut cx).expect("attached");
    assert!(app.stack.tick(&mut cx, Tick { number: 0 }));
    assert_eq!(cx.world().scene(), None, "not yet");
    assert!(app.stack.tick(&mut cx, Tick { number: 1 }));
    assert_eq!(cx.world().scene(), Some("scenes/level.ron"));
    let names: Vec<String> = (cx.world().query::<&crate::Name>())
        .map(|name| name.0.clone())
        .collect();
    assert_eq!(names, ["Level"], "the level's entities alone");

    let mut world = World::default();
    let mut game = Host::new(None).expect("Luau starts");
    let ran = called::<()>(&mut game, &mut world, "gg.change_scene(2)", ());
    assert_eq!(code_of(&ran), Some("script.bad_argument"));
    let grant = Grant::parse(["write:Name"]).expect("a grant");
    let held = Held::new("mover".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let asked = "gg.change_scene(\"scenes/level.ron\")";
    let ran = called::<()>(&mut modded, &mut world, asked, ());
    assert_eq!(code_of(&ran), Some("mod.ungranted"));
    assert_eq!(world.scene_asked(), None);
    let chunk = format!("{asked}\nreturn gg.declare(\"Early\", {{}})");
    assert_eq!(
        refused("change-scene-chunk", &chunk).code(),
        "script.loading"
    );
}

/// Begins a tick, as the layer stack does, then runs `between`, as a layer's code would, then
/// `host`'s scripts.
fn tick_with(cx: &mut Context, host: &mut Scripts, between: impl FnOnce(&mut World)) {
    cx.world_mut().take_player_input(&mut Vec::new());
    between(cx.world_mut());
    host.run(cx.world_mut());
}

/// The tally's counts: `starts`, `ends`, `worth`.
fn tallied(world: &World) -> [f64; 3] {
    let ledger = world.entities(Some("Tally")).expect("declared").next();
    let ledger = ledger.expect("a tally");
    ["starts", "ends", "worth"].map(|field| match world.get_field(ledger, "Tally", field) {
        Ok(Value::F64(x)) => x,
        other => panic!("a number, not {other:?}"),
    })
}

#[test]
fn added_runs_once_for_each_entity_and_removed_once_its_started_component_leaves() {
    let dir = Scratch::new("luau-hooks");
    let scripts = [("scripts/tally.luau", TALLY), ("scripts/life.luau", LIFE)];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    let ledger = world.spawn(());
    world.add_default(ledger, "Tally").expect("added");
    let at = |translation| crate::Transform {
        translation,
        ..crate::Transform::IDENTITY
    };
    let parent = world.spawn(at(DVec3::new(10.0, 0.0, 0.0)));
    let child = world.spawn((Mover::new(), at(DVec3::new(1.0, 2.0, 3.0))));
    world.set_parent(child, Some(parent)).expect("both alive");
    // Given its component outside a tick, as a scene's load gives it.
    world.add_default(child, "Life").expect("added");
    world
        .set_field(child, "Life", "worth", &Value::F64(5.0))
        .expect("set");
    let steps = |world: &World, entity| world.get::<Mover>(entity).expect("a mover").steps;
    tick_with(&mut cx, &mut host, |_| {});
    tick_with(&mut cx, &mut host, |_| {});
    assert_eq!(steps(cx.world(), child), 102, "added once, then each tick");
    assert_eq!(tallied(cx.world()), [1.0, 0.0, 0.0]);

    // Its parent despawned takes it too, and its script's next pass hears of it.
    tick_with(&mut cx, &mut host, |world| {
        world.despawn(parent).expect("alive")
    });
    let world = cx.world();
    assert_eq!(tallied(world), [1.0, 1.0, 5.0]);
    let at = world.get_field(ledger, "Tally", "at").expect("a tally");
    assert_eq!(
        at,
        Value::Vec3(Vec3::new(11.0, 2.0, 3.0)),
        "where it was in the world"
    );
    let alive = world.get_field(ledger, "Tally", "alive").expect("a tally");
    assert_eq!(alive, Value::Bool(false));

    // Taken away from a live entity, then given again: `removed`, then `added` again.
    let world = cx.world_mut();
    let kept = world.spawn(Mover::new());
    world.add_default(kept, "Life").expect("added");
    tick_with(&mut cx, &mut host, |_| {});
    tick_with(&mut cx, &mut host, |world| {
        world.remove_named(kept, "Life").expect("had it")
    });
    assert_eq!(tallied(cx.world()), [2.0, 2.0, 8.0]);
    let alive = cx
        .world()
        .get_field(ledger, "Tally", "alive")
        .expect("a tally");
    assert_eq!(alive, Value::Bool(true));
    tick_with(&mut cx, &mut host, |world| {
        world.add_default(kept, "Life").expect("added")
    });
    assert_eq!(tallied(cx.world()), [3.0, 2.0, 8.0]);

    // Given and taken before its script's pass: never started, so neither hook runs.
    tick_with(&mut cx, &mut host, |world| {
        let brief = world.spawn(Mover::new());
        world.add_default(brief, "Life").expect("added");
        world.despawn(brief).expect("alive");
    });
    assert_eq!(tallied(cx.world()), [3.0, 2.0, 8.0]);
    // Despawned, as a layer's code does.
    tick_with(&mut cx, &mut host, |world| {
        world.despawn(kept).expect("alive")
    });
    assert_eq!(tallied(cx.world()), [3.0, 3.0, 11.0]);
    // A clear forgets what the hooks await, so nothing is `removed`, and the new tally counts from
    // nothing.
    let again = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(again, "Life").expect("added");
    tick_with(&mut cx, &mut host, |_| {});
    tick_with(&mut cx, &mut host, |world| {
        world.clear();
        let ledger = world.spawn(());
        world.add_default(ledger, "Tally").expect("added");
    });
    assert_eq!(tallied(cx.world()), [0.0, 0.0, 0.0]);
}

#[test]
fn what_hooks_await_is_kept_by_copies_and_saves() {
    let dir = Scratch::new("luau-hooks-saved");
    let scripts = [("scripts/tally.luau", TALLY), ("scripts/life.luau", LIFE)];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    world
        .register_saved::<crate::ecs::Gone>()
        .expect("registered");
    world
        .register_saved::<crate::ecs::Started>()
        .expect("registered");
    let ledger = world.spawn(());
    world.add_default(ledger, "Tally").expect("added");
    let [going, staying] = [world.spawn(Mover::new()), world.spawn(Mover::new())];
    for entity in [going, staying] {
        world.add_default(entity, "Life").expect("added");
    }
    tick_with(&mut cx, &mut host, |_| {});
    // Gone after the scripts ran, so the next pass hears of it.
    let world = cx.world_mut();
    world
        .set_field(going, "Life", "worth", &Value::F64(7.0))
        .expect("set");
    world.despawn(going).expect("alive");
    let mut text = String::new();
    cx.world().save_whole(&mut text).expect("saved");
    let mut copy = cx.world().clone();
    let mut loaded = cx.world().clone();
    loaded
        .load_whole(text.lines().enumerate(), true)
        .expect("loads");
    for world in [cx.world_mut(), &mut copy, &mut loaded] {
        host.run(world);
        assert_eq!(
            tallied(world),
            [2.0, 1.0, 7.0],
            "no `added` again, and `removed` once"
        );
    }
}

#[test]
fn a_hook_that_isn_t_a_function_or_a_field_named_as_one_is_refused() {
    for (name, text) in [
        (
            "hook-number",
            "local Hooked = gg.declare(\"Hooked\", {})\nHooked.added = 3\nreturn Hooked",
        ),
        (
            "hook-field",
            "return gg.declare(\"Hooked\", { removed = 1 })",
        ),
        (
            "hook-received",
            "return gg.declare(\"Hooked\", { received = 1 })",
        ),
    ] {
        assert_eq!(refused(name, text).code(), "script.bad", "{name}");
    }
}

/// Counts on the tally what it receives: `Paid` adds up its `amount` and keeps its `at` and
/// `flag`. `Echo` sends `Paid` to its `back`. `told` is 10 from `added`, plus one for each `Paid`
/// received.
const EAR: &str = r#"
local Tally = gg.component("Tally")
local Ear = gg.declare("Ear", { told = 0 })

local function tally()
    return gg.each("Tally")[1]
end

function Ear.added(entity)
    local tally = tally()
    tally[Tally.starts] = tally[Tally.starts] + 1
    entity[Ear.told] = 10
end

function Ear.received(entity, name, event)
    if name == "Paid" then
        local tally = tally()
        tally[Tally.ends] = tally[Tally.ends] + 1
        tally[Tally.worth] = tally[Tally.worth] + event.amount
        if event.amount == 100 then assert(event.at.w == 4) end
        tally[Tally.at] = event.at
        tally[Tally.alive] = event.flag
        entity[Ear.told] = entity[Ear.told] + 1
    elseif name == "Echo" then
        gg.send(event.back, "Paid", { amount = 100, at = vector.create(1, 2, 3, 4), flag = false })
    end
end

return Ear
"#;

#[derive(Reflect)]
struct Paid {
    amount: f64,
    at: Vec3,
    flag: bool,
}

#[derive(Reflect)]
struct Echo {
    back: Entity,
}

fn told(world: &World, entity: Entity) -> Value {
    world.get_field(entity, "Ear", "told").expect("an ear")
}

#[test]
fn an_event_sent_to_an_entity_is_received_once_by_its_scripts_in_the_next_tick() {
    let dir = Scratch::new("luau-events");
    let scripts = [("scripts/tally.luau", TALLY), ("scripts/ear.luau", EAR)];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    let ledger = world.spawn(());
    world.add_default(ledger, "Tally").expect("added");
    let ear = world.spawn(());
    world.add_default(ear, "Ear").expect("added");
    let deaf = world.spawn(());
    tick_with(&mut cx, &mut host, |_| {});
    assert_eq!(tallied(cx.world()), [1.0, 0.0, 0.0]);

    let paid = Paid {
        amount: 5.0,
        at: Vec3::new(4.0, 5.0, 6.0),
        flag: true,
    };
    tick_with(&mut cx, &mut host, |world| {
        world.send(ear, "Paid", &paid).expect("alive");
        world.send(deaf, "Paid", &paid).expect("alive");
    });
    assert_eq!(tallied(cx.world()), [1.0, 0.0, 0.0], "not in the tick sent");
    tick_with(&mut cx, &mut host, |_| {});
    let world = cx.world();
    assert_eq!(tallied(world), [1.0, 1.0, 5.0], "once, by the ear only");
    let at = world.get_field(ledger, "Tally", "at").expect("a tally");
    assert_eq!(at, Value::Vec3(Vec3::new(4.0, 5.0, 6.0)));
    assert_eq!(told(world, ear), Value::F64(11.0));
    tick_with(&mut cx, &mut host, |_| {});
    assert_eq!(tallied(cx.world()), [1.0, 1.0, 5.0], "received in one tick");

    // A script's send is received in the tick after it too.
    tick_with(&mut cx, &mut host, |world| {
        world.send(ear, "Echo", &Echo { back: ear }).expect("alive");
    });
    tick_with(&mut cx, &mut host, |_| {});
    assert_eq!(tallied(cx.world()), [1.0, 1.0, 5.0]);
    tick_with(&mut cx, &mut host, |_| {});
    let world = cx.world();
    assert_eq!(tallied(world), [1.0, 2.0, 105.0]);
    let alive = world.get_field(ledger, "Tally", "alive").expect("a tally");
    assert_eq!(alive, Value::Bool(false));

    // Sent between ticks to an entity its script hasn't come to: `added` runs first.
    let world = cx.world_mut();
    let new = world.spawn(());
    world.add_default(new, "Ear").expect("added");
    world.send(new, "Paid", &paid).expect("alive");
    tick_with(&mut cx, &mut host, |_| {});
    assert_eq!(
        told(cx.world(), new),
        Value::F64(11.0),
        "added, then received"
    );
    assert_eq!(tallied(cx.world()), [2.0, 3.0, 110.0]);

    // Sent to an entity that loses the component, or is despawned, before the pass: not received.
    tick_with(&mut cx, &mut host, |world| {
        world.send(new, "Paid", &paid).expect("alive");
        world.send(ear, "Paid", &paid).expect("alive");
    });
    tick_with(&mut cx, &mut host, |world| {
        world.remove_named(new, "Ear").expect("had it");
        world.despawn(ear).expect("alive");
    });
    assert_eq!(tallied(cx.world()), [2.0, 3.0, 110.0]);
    let error = cx.world_mut().send(ear, "Paid", &paid).expect_err("dead");
    assert_eq!(error.code(), "ecs.no_entity");
}

#[test]
fn events_waiting_to_be_received_are_kept_by_copies_and_saves() {
    let dir = Scratch::new("luau-events-saved");
    let scripts = [("scripts/tally.luau", TALLY), ("scripts/ear.luau", EAR)];
    let (mut cx, mut host) = loaded(&dir, &scripts);
    let world = cx.world_mut();
    world
        .register_saved::<crate::ecs::Events>()
        .expect("registered");
    let ledger = world.spawn(());
    world.add_default(ledger, "Tally").expect("added");
    let ear = world.spawn(());
    world.add_default(ear, "Ear").expect("added");
    tick_with(&mut cx, &mut host, |world| {
        let paid = Paid {
            amount: 7.0,
            at: Vec3::new(1.0, 1.0, 1.0),
            flag: false,
        };
        world.send(ear, "Paid", &paid).expect("alive");
    });
    let mut text = String::new();
    cx.world().save_whole(&mut text).expect("saved");
    let mut copy = cx.world().clone();
    let mut loaded = cx.world().clone();
    loaded
        .load_whole(text.lines().enumerate(), true)
        .expect("loads");
    for world in [cx.world_mut(), &mut copy, &mut loaded] {
        world.take_player_input(&mut Vec::new());
        host.run(world);
        assert_eq!(tallied(world), [1.0, 1.0, 7.0], "received once");
    }
}

#[test]
fn a_chunk_that_sends_an_event_is_refused() {
    let text = "gg.send(gg.entity, \"Paid\")\nreturn gg.declare(\"Sender\", {})";
    assert_eq!(refused("send-chunk", text).code(), "script.loading");
}

/// Steps a mover by the module `scripts/tuning.luau`'s `by`, through `require`.
const TUNED: &str = "local Tuning = require(\"./tuning\")\n\
        local Mover = gg.component(\"Mover\")\n\
        local Tuned = gg.declare(\"Tuned\", {})\n\
        function Tuned.tick(entity, dt)\n\
            entity[Mover.steps] = Tuning.step(entity[Mover.steps])\n\
        end\n\
        return Tuned\n";

/// A module whose `step` adds `by`, through a module of its own.
fn tuning(by: u32) -> String {
    format!(
        "local Add = require(\"./lib/add\")\n\
             return {{ by = {by}, step = function(steps) return Add.add(steps, {by}) end }}\n"
    )
}

const ADD: &str = "return { add = function(a, b) return a + b end }\n";

/// Applies `text` at `path`, as a save does.
fn save(cx: &mut Context, path: &str, text: impl Into<String>) -> Result<Done> {
    cx.apply_edit(Edit::Script {
        path: path.to_owned(),
        text: text.into(),
    })
}

/// A script loads the modules it requires, and those they require, from beside it. A module's
/// save reloads the scripts that require it, directly or not, from the next tick.
///
/// A module that fails changes nothing, and neither does one that declares a component.
#[test]
fn scripts_share_modules_and_a_module_s_save_reloads_those_that_require_it() {
    let dir = Scratch::new("luau-modules");
    fs::create_dir_all(dir.0.join("scripts/lib")).expect("a directory");
    fs::write(dir.0.join("scripts/tuning.luau"), tuning(1)).expect("written");
    fs::write(dir.0.join("scripts/lib/add.luau"), ADD).expect("written");
    let (mut cx, mut host) = loaded(&dir, &[("scripts/tuned.luau", TUNED)]);
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    let steps = |cx: &Context| cx.world().get::<Mover>(mover).expect("a mover").steps;
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 1);

    save(&mut cx, "scripts/tuning.luau", tuning(10)).expect("reloaded");
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 11);
    let add = ADD.replace("a + b", "a + b * 100");
    save(&mut cx, "scripts/lib/add.luau", add).expect("reloaded");
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 1011);

    let refused = |result: Result<Done>| result.expect_err("refused").code().to_string();
    assert_eq!(
        refused(save(&mut cx, "scripts/tuning.luau", "return {")),
        "script.bad"
    );
    let declares = "return gg.declare(\"Tuning\", {})\n";
    assert_eq!(
        refused(save(&mut cx, "scripts/tuning.luau", declares)),
        "script.bad"
    );
    let assigns = "local n = 0\nreturn { step = function(s) n = n + 1 return s end }\n";
    assert_eq!(
        refused(save(&mut cx, "scripts/tuning.luau", assigns)),
        "script.state"
    );
    let spawns = "gg.spawn()\nreturn {}\n";
    assert_eq!(
        refused(save(&mut cx, "scripts/tuning.luau", spawns)),
        "script.loading"
    );
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 2011, "it runs as it did");

    // A module's table is frozen, because a chunk's state is.
    let writes = TUNED.replace(
        "entity[Mover.steps] = Tuning.step(entity[Mover.steps])",
        "Tuning.by = 0",
    );
    save(&mut cx, "scripts/tuned.luau", writes).expect("reloaded");
    host.run(cx.world_mut());
    assert_eq!(steps(&cx), 2011, "the tick failed");

    let applied = cx.script.hosts.applied();
    let paths: Vec<&str> = applied.iter().map(|(path, _)| path.as_str()).collect();
    let modules = ["scripts/lib/add.luau", "scripts/tuning.luau"];
    assert_eq!(paths, [modules[0], modules[1], "scripts/tuned.luau"]);
}

/// `require` takes a path from the requiring file's folder. A module not there, one required
/// outside a chunk, and modules requiring each other are refused.
#[test]
fn a_module_not_there_or_in_a_cycle_is_refused() {
    let missing = "local M = require(\"./none\")\nreturn gg.declare(\"Missing\", {})\n";
    assert_eq!(
        refused("module-missing", missing).code(),
        "script.no_module"
    );
    let bare = "local M = require(\"none\")\nreturn gg.declare(\"Bare\", {})\n";
    assert_eq!(refused("module-bare", bare).code(), "script.no_module");

    let dir = Scratch::new("luau-module-cycle");
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    fs::write(dir.0.join("scripts/a.luau"), "return require(\"./b\")\n").expect("written");
    fs::write(dir.0.join("scripts/b.luau"), "return require(\"./a\")\n").expect("written");
    let cycle = "local A = require(\"./a\")\nreturn gg.declare(\"Cycle\", {})\n";
    let mut cx = Context::seeded(1).root(&dir.0);
    let path = dir.0.join("scripts/cycle.luau");
    fs::write(&path, cycle).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    let error = host.load(&mut cx, &path).expect_err("refused");
    assert_eq!(error.code(), "script.module_cycle", "{error}");
    let chain = "scripts/a.luau requires scripts/b.luau requires scripts/a.luau";
    assert!(error.to_string().contains(chain), "{error}");

    let late = "local T = gg.declare(\"Late\", {})\n\
            function T.tick(entity) require(\"./a\") end\n\
            return T\n";
    let (mut cx, mut host) = loaded(&dir, &[("scripts/late.luau", late)]);
    let entity = cx.world_mut().spawn(());
    cx.world_mut().add_default(entity, "Late").expect("added");
    host.run(cx.world_mut());
}

/// A folder's module loads whether a script before or after it requires it, or none does. An
/// edit adds a module to a folder, or outside any. A module never declares a component.
#[test]
fn a_folder_s_modules_load_beside_its_scripts_and_one_added_loads_through_an_edit() {
    let dir = Scratch::new("luau-folder-modules");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(scripts.join("lib")).expect("a directory");
    // `aaa.luau` is a module that sorts first and none requires; `tuned.luau` sorts before
    // `tuning.luau`, which it requires.
    fs::write(scripts.join("aaa.luau"), "return { unused = true }\n").expect("written");
    fs::write(scripts.join("tuned.luau"), TUNED).expect("written");
    fs::write(scripts.join("tuning.luau"), tuning(2)).expect("written");
    fs::write(scripts.join("lib/add.luau"), ADD).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    let declared = host.load_folder(&mut cx, &scripts).expect("loaded");
    assert_eq!(declared, ["Tuned"]);
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 2);

    save(&mut cx, "scripts/more.luau", "return { more = 1 }\n").expect("added in the folder");
    save(&mut cx, "shared/more.luau", "return { more = 1 }\n").expect("added outside");
    let declares = stepper(1, "by = 1");
    let unknown = save(&mut cx, "shared/step.luau", declares).expect_err("a script outside");
    assert_eq!(unknown.code(), "script.unknown");
    // A file saved empty first is a module, and a script once its text declares a component.
    save(&mut cx, "scripts/foe.luau", "").expect("a module");
    let foe = "return gg.declare(\"Foe\", { health = 3 })\n";
    save(&mut cx, "scripts/more.luau", "return require(\"./foe\")\n").expect("reloaded");
    let required = save(&mut cx, "scripts/foe.luau", foe).expect_err("a module requires it");
    assert_eq!(required.code(), "script.bad");
    save(&mut cx, "scripts/more.luau", "return { more = 1 }\n").expect("reloaded");
    let broken = format!("error(\"broken\")\n{foe}");
    save(&mut cx, "scripts/foe.luau", broken).expect_err("it fails as it runs");
    let text = |cx: &Context| {
        let applied = cx.script.hosts.applied().into_iter();
        let mut texts = applied.filter(|(path, _)| path == "scripts/foe.luau");
        (texts.next().expect("loaded").1, texts.count())
    };
    assert_eq!(text(&cx), (String::new(), 0), "a module as it was");
    save(&mut cx, "scripts/foe.luau", foe).expect("a script");
    assert_eq!(text(&cx), (foe.to_owned(), 0));
    assert!(cx.world().component_named("Foe").is_some());
    // A script becomes a module at a save that returns something and declares none. Its file read
    // as it's written, which returns nothing, leaves it a script.
    let entity = cx.world_mut().spawn(());
    cx.world_mut().add_default(entity, "Foe").expect("added");
    let cut = save(&mut cx, "scripts/foe.luau", "").expect_err("cut short");
    assert_eq!(cut.code(), "script.bad");
    let counts = "local hits = 0\nreturn function() hits += 1 end\n";
    save(&mut cx, "scripts/foe.luau", counts).expect_err("a module keeps no state");
    assert_eq!(text(&cx), (foe.to_owned(), 0), "a script as it was");
    let module = "return { more = 1 }\n";
    save(&mut cx, "scripts/foe.luau", module).expect("a module");
    assert_eq!(text(&cx), (module.to_owned(), 0));
    save(&mut cx, "scripts/more.luau", "return require(\"./foe\")\n").expect("it's required");
    save(&mut cx, "scripts/more.luau", module).expect("reloaded");
    save(&mut cx, "scripts/foe.luau", foe).expect("a script again");
    assert_eq!(text(&cx), (foe.to_owned(), 0));
    let health = cx.world().get_field(entity, "Foe", "health").expect("kept");
    assert_eq!(health, crate::reflect::Value::F64(3.0));
    let uses = TUNED.replace("./tuning", "../shared/more");
    let uses = uses.replace("Tuning.step(entity[Mover.steps])", "Tuning.more");
    save(&mut cx, "scripts/tuned.luau", uses).expect("reloaded");
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 1);
}

/// Files loaded as a list, as the player loads its package's, take a module that declares no
/// component beside the scripts, and load a module a script before it required only once.
#[test]
fn listed_files_load_modules_beside_scripts() {
    let dir = Scratch::new("luau-files");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(scripts.join("lib")).expect("a directory");
    fs::write(scripts.join("lib/add.luau"), ADD).expect("written");
    // `tuned.luau` requires `tuning.luau`, which comes after it.
    fs::write(scripts.join("aaa.luau"), "return { unused = true }\n").expect("written");
    fs::write(scripts.join("tuned.luau"), TUNED).expect("written");
    fs::write(scripts.join("tuning.luau"), tuning(2)).expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    let files = [
        "scripts/aaa.luau",
        "scripts/tuned.luau",
        "scripts/tuning.luau",
    ];
    let declared = host.load_files(&mut cx, files).expect("loaded");
    assert_eq!(declared, ["Tuned"]);
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 2);
}

/// A development build's watch loads a module a saved script newly requires, before the script.
/// A script saved before its module is there loads once the module is saved.
#[cfg(feature = "dev")]
#[test]
fn a_module_a_saved_script_requires_loads_with_it() {
    let dir = Scratch::new("luau-module-watch");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(scripts.join("lib")).expect("a directory");
    fs::write(
        scripts.join("tuned.luau"),
        stepper(1, "by = 1").replace("Step", "Tuned"),
    )
    .expect("written");
    let mut host = Scripts::new().expect("Luau starts");
    host.load(&mut cx, scripts.join("tuned.luau"))
        .expect("loaded");
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    let mut stack = crate::layer::Stack::default();
    let mut look = |cx: &mut Context| {
        // Past the look's least time apart, and the stamp's resolution.
        std::thread::sleep(std::time::Duration::from_millis(250));
        look(cx, &mut stack);
    };

    fs::write(scripts.join("tuning.luau"), tuning(3)).expect("written");
    fs::write(scripts.join("lib/add.luau"), ADD).expect("written");
    fs::write(scripts.join("tuned.luau"), TUNED).expect("written");
    look(&mut cx);
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 3);

    let later = TUNED.replace("./tuning", "./later");
    fs::write(scripts.join("tuned.luau"), later).expect("written");
    look(&mut cx);
    host.run(cx.world_mut());
    assert_eq!(
        cx.world().get::<Mover>(mover).expect("a mover").steps,
        6,
        "runs as it did"
    );
    fs::write(scripts.join("later.luau"), tuning(100)).expect("written");
    look(&mut cx);
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 106);
}

/// Files saved together in a loaded folder load in the order they need each other, by modules and
/// by components. One refused for what another file lacked loads as that file is saved. A module's
/// reload warns of a script that fails with it only if no file saved with it has the script load.
#[cfg(feature = "dev")]
#[test]
fn files_saved_in_a_folder_load_after_what_they_need() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("luau-folder-watch");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(scripts.join("lib")).expect("a directory");
    let write = |name: &str, text: &str| fs::write(scripts.join(name), text).expect("written");
    write("tuned.luau", &stepper(1, "by = 1").replace("Step", "Tuned"));
    let mut host = Scripts::new().expect("Luau starts");
    host.load_folder(&mut cx, &scripts).expect("loaded");
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    let mut stack = crate::layer::Stack::default();
    // The steps the mover takes in a tick after a look.
    let mut stepped = |cx: &mut Context| {
        // Past the look's least time apart, and the stamp's resolution.
        std::thread::sleep(std::time::Duration::from_millis(250));
        look(cx, &mut stack);
        let steps = |cx: &Context| cx.world().get::<Mover>(mover).expect("a mover").steps;
        let before = steps(cx);
        host.run(cx.world_mut());
        steps(cx) - before
    };
    let names = |own: &str, other: &str| {
        format!("local Other = gg.component(\"{other}\")\nreturn gg.declare(\"{own}\", {{}})\n")
    };
    let declared = |cx: &Context, name: &str| cx.world().component_named(name).is_some();
    let text = |cx: &Context, name: &str| cx.script.hosts.text(&format!("scripts/{name}.luau"));

    write("tuned.luau", TUNED);
    write("tuning.luau", &tuning(3));
    write("lib/add.luau", ADD);
    write("ash.luau", &names("Ash", "Birch"));
    write("birch.luau", "return gg.declare(\"Birch\", {})\n");
    write("cedar.luau", &names("Cedar", "Elm"));
    write("alder.luau", "return gg.declare(\"Alder\", {})\n");
    assert_eq!(stepped(&mut cx), 3, "a script and its new modules");
    assert!(declared(&cx, "Ash"), "after the script it names");
    assert!(!declared(&cx, "Cedar"), "names a component not there");

    // The script's chunk fails until its module has `fresh`. The module names the script's
    // component, which the script declared before.
    let fresh = TUNED.replace("local Mover", "local fresh = Tuning.fresh * 2\nlocal Mover");
    write(
        "tuned.luau",
        &fresh.replace(
            "Tuning.step(entity[Mover.steps])",
            "entity[Mover.steps] + fresh",
        ),
    );
    assert_eq!(stepped(&mut cx), 3, "runs as it did");
    write(
        "tuning.luau",
        "local _Tuned = gg.component(\"Tuned\")\nreturn { fresh = 5 }\n",
    );
    write("elm.luau", "return gg.declare(\"Elm\", {})\n");
    write("foe.luau", "return {}\n");
    write(
        "zed.luau",
        "require(\"./foe\")\nreturn gg.declare(\"Zed\", {})\n",
    );
    let rune = "local power = require(\"./tuning\").rune * 2\nreturn gg.declare(\"Rune\", {})\n";
    write("rune.luau", rune);
    assert_eq!(stepped(&mut cx), 10, "its module saved");
    assert!(declared(&cx, "Cedar"), "the script it names saved");
    assert!(declared(&cx, "Zed") && !declared(&cx, "Rune"));

    // The script requires a new module, which requires one that fails.
    write("tuned.luau", &TUNED.replace("./tuning", "./outer"));
    write("outer.luau", "return require(\"./later\")\n");
    write("later.luau", "return {\n");
    // A script that needs one of a pair that name each other goes after both. A module becomes a
    // script after the script that no longer requires it. A script refused is renamed.
    write(
        "ash.luau",
        &names("Ash", "Birch").replace("{}", "{ power = 5 }"),
    );
    write(
        "birch.luau",
        &names("Birch", "Ash").replace("{}", "{ power = 5 }"),
    );
    let alder = "assert(gg.component(\"Ash\").power)\nreturn gg.declare(\"Alder\", {})\n";
    write("alder.luau", alder);
    write("foe.luau", "return gg.declare(\"Foe\", {})\n");
    write("zed.luau", "return gg.declare(\"Zed\", {})\n");
    fs::rename(scripts.join("rune.luau"), scripts.join("glyph.luau")).expect("renamed");
    assert_eq!(stepped(&mut cx), 10, "runs as it did");
    assert_eq!(text(&cx, "alder").as_deref(), Some(alder));
    assert!(declared(&cx, "Foe"), "nothing requires it now");
    write("later.luau", &tuning(100));
    write("tuning.luau", "return { fresh = 5, rune = 2 }\n");
    assert_eq!(stepped(&mut cx), 100, "its module's module saved");
    assert_eq!(text(&cx, "rune"), None, "its file is gone");
    assert_eq!(text(&cx, "glyph").as_deref(), Some(rune));

    // The script's old text fails with the module saved with its new one.
    let bad = || {
        logged
            .codes
            .try_iter()
            .filter(|code| code == "script.bad")
            .count()
    };
    assert!(bad() > 0);
    let runes = rune.replace(".rune", ".runes");
    write("tuning.luau", "return { fresh = 5, runes = 2 }\n");
    write("glyph.luau", &runes);
    let lib = "local _Ember = gg.component(\"Ember\")\nreturn { lib = 1 }\n";
    let ember = "return gg.declare(\"Ember\", {})\n";
    write("coal.luau", lib);
    write("ember.luau", ember);
    stepped(&mut cx);
    assert_eq!(text(&cx, "glyph").as_ref(), Some(&runes));
    assert_eq!(text(&cx, "ember").as_deref(), Some(ember));
    assert_eq!(bad(), 0);

    // It warns if no text that loads comes after: the script's save is refused, then is the text
    // that runs already, or a second module's is refused.
    write("glyph.luau", &runes.replace(".runes", ".none"));
    // A component moves to a file that was a module, whose text its script takes.
    write("coal.luau", ember);
    write("ember.luau", lib);
    stepped(&mut cx);
    assert_eq!(bad(), 1, "refused");
    assert_eq!(text(&cx, "coal").as_deref(), Some(ember));
    assert_eq!(text(&cx, "ember").as_deref(), Some(lib));
    write("glyph.luau", &runes);
    write("tuning.luau", "return { fresh = 5 }\n");
    // It moves back, a file at a time.
    write("ember.luau", ember);
    stepped(&mut cx);
    assert_eq!(bad(), 1, "the text that runs fails with the module");
    assert_eq!(text(&cx, "ember").as_deref(), Some(lib), "declared still");
    let both = runes.replace("* 2", "* require(\"./spare\").two");
    write("glyph.luau", &both);
    write("tuning.luau", "return { fresh = 5, runes = 2 }\n");
    write("spare.luau", "return { two = 2 }\n");
    write("coal.luau", lib);
    stepped(&mut cx);
    assert_eq!(bad(), 0);
    assert_eq!(text(&cx, "glyph"), Some(both));
    assert_eq!(text(&cx, "ember").as_deref(), Some(ember));
    write("tuning.luau", "return { fresh = 5 }\n");
    write("spare.luau", "error(\"none\")\n");
    stepped(&mut cx);
    assert_eq!(
        bad(),
        2,
        "a module, and the script that fails with the other"
    );
}

/// A refused save's warning says whether the script runs as it did, or never ran.
#[test]
fn a_refused_save_says_whether_its_script_runs() {
    let dir = Scratch::new("luau-refused-save");
    let (mut cx, mut host) = loaded(&dir, &[]);
    host.load_folder(&mut cx, "scripts").expect("loaded");
    let log = dir.0.join("log");
    let file = fs::File::create(&log).expect("made");
    let lines = tracing_subscriber::fmt::layer().with_writer(std::sync::Mutex::new(file));
    let _logged = crate::testing::logged_with(lines);
    let [never, ran] = [
        "; it runs nothing until a save of it loads",
        "; the script runs as it did",
    ];
    let said = |text: &str| {
        fs::read_to_string(&log)
            .expect("read")
            .matches(text)
            .count()
    };
    save(&mut cx, "scripts/foe.luau", "error(1)").expect_err("it fails");
    assert_eq!((said(never), said(ran)), (1, 0));
    save(
        &mut cx,
        "scripts/foe.luau",
        "return gg.declare(\"Foe\", {})",
    )
    .expect("a script");
    save(&mut cx, "scripts/foe.luau", "error(1)").expect_err("it fails");
    assert_eq!((said(never), said(ran)), (1, 1));
}

/// A restored run loads a script whose module's file fails as its snapshot held them, warning
/// why. Its watch then reads the files, so a fixed module reloads the script.
#[cfg(feature = "dev")]
#[test]
fn a_restore_loads_a_script_that_fails_as_its_snapshot_held_it() {
    let dir = Scratch::new("luau-module-restore");
    fs::create_dir_all(dir.0.join("scripts/lib")).expect("a directory");
    let scripts = dir.0.join("scripts");
    fs::write(scripts.join("tuning.luau"), tuning(3)).expect("written");
    fs::write(scripts.join("lib/add.luau"), ADD).expect("written");
    let (cx, _host) = loaded(&dir, &[("scripts/tuned.luau", TUNED)]);
    let applied = cx.script.hosts.applied();
    fs::write(scripts.join("tuning.luau"), "error(\"broken\")\n").expect("written");

    // Without a snapshot's texts, the load fails.
    let (mut cx, _) = loaded(&dir, &[]);
    let failed = Scripts::new()
        .expect("Luau starts")
        .load(&mut cx, scripts.join("tuned.luau"));
    assert_eq!(
        failed.map_err(|error| error.code().as_str()),
        Err("script.bad")
    );

    let (mut cx, _) = loaded(&dir, &[]);
    let logged = crate::testing::logged();
    cx.script.hosts.keep(&applied);
    let mut host = Scripts::new().expect("Luau starts");
    host.load(&mut cx, scripts.join("tuned.luau"))
        .expect("loaded as the snapshot held it");
    cx.script.hosts.keep(&[]);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "script.bad"), "{codes:?}");
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Tuned").expect("added");
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 3);

    let mut stack = crate::layer::Stack::default();
    std::thread::sleep(std::time::Duration::from_millis(250));
    look(&mut cx, &mut stack);
    host.run(cx.world_mut());
    assert_eq!(
        cx.world().get::<Mover>(mover).expect("a mover").steps,
        6,
        "the broken file refused"
    );
    fs::write(scripts.join("tuning.luau"), tuning(100)).expect("written");
    std::thread::sleep(std::time::Duration::from_millis(250));
    look(&mut cx, &mut stack);
    host.run(cx.world_mut());
    assert_eq!(cx.world().get::<Mover>(mover).expect("a mover").steps, 106);
}

/// A restored run's folder keeps the component of a script whose file declares none any more, as
/// read while it's written or with a typo: the script loads as the snapshot held it, before those
/// that name its component. A file that is a module now loads as one.
#[test]
fn a_restored_folder_keeps_the_component_of_a_script_that_lost_its_declaration() {
    let dir = Scratch::new("luau-folder-restore");
    let scripts = dir.0.join("scripts");
    let foe = "local Foe = gg.declare(\"Foe\", { worth = 2 })\nreturn Foe\n";
    // First in the folder's order, but for its need of `Foe`.
    let ally = "local Foe = gg.component(\"Foe\")\n\
            local Ally = gg.declare(\"Ally\", { by = 1 })\n\
            function Ally.added(entity) entity[Ally.by] = entity[Foe.worth] end\n\
            return Ally\n";
    let applied = [("ally", ally), ("foe", foe)];
    let applied = applied.map(|(name, text)| (format!("scripts/{name}.luau"), text.to_owned()));
    let restored = |ally: &str, foe: &str| {
        let (mut cx, mut host) = loaded(&dir, &[]);
        fs::write(scripts.join("ally.luau"), ally).expect("written");
        fs::write(scripts.join("foe.luau"), foe).expect("written");
        let logged = crate::testing::logged();
        cx.script.hosts.keep(&applied);
        let declared = host.load_folder(&mut cx, "scripts");
        cx.script.hosts.keep(&[]);
        let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
        (declared.expect("loaded"), codes.collect::<Vec<_>>())
    };
    let both = ["Ally", "Foe"].map(str::to_owned).to_vec();
    assert_eq!(restored(ally, foe), (both.clone(), Vec::new()));
    let refused = vec!["script.bad".to_owned()];
    for broken in ["", "-- Foe", &foe.replace("declare", "declar")] {
        assert_eq!(
            restored(ally, broken),
            (both.clone(), refused.clone()),
            "{broken:?}"
        );
    }
    let alone = "return gg.declare(\"Ally\", {})\n";
    let ally = vec!["Ally".to_owned()];
    assert_eq!(
        restored(alone, "return { worth = 2 }\n"),
        (ally, Vec::new())
    );
}

/// A script's file emptied loads as a module where its old text doesn't load any more, as one that
/// names a type the code dropped, and the modules its old text needs stay as their files have them.
/// A module that returns nothing is one still, though it names `gg.declare`.
#[test]
fn a_restored_folder_takes_an_emptied_script_whose_old_text_fails() {
    let dir = Scratch::new("luau-folder-emptied");
    let restored = |applied: &[(&str, &str)], files: &[(&str, &str)]| {
        let (mut cx, mut host) = loaded(&dir, &[]);
        for (name, text) in files {
            fs::write(dir.0.join("scripts").join(name), text).expect("written");
        }
        let logged = crate::testing::logged();
        let applied = applied.iter();
        let applied = applied.map(|(name, text)| (format!("scripts/{name}"), (*text).to_owned()));
        cx.script.hosts.keep(&applied.collect::<Vec<_>>());
        let declared = host.load_folder(&mut cx, "scripts");
        cx.script.hosts.keep(&[]);
        let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
        (declared.expect("loaded"), codes.collect::<Vec<_>>())
    };
    let ally = "local lib = require(\"./lib\")\nreturn gg.declare(\"Ally\", { by = lib.by })\n";
    let foe = "local lib = require(\"./lib\")\nreturn gg.declare(\"Foe\", { by = lib.by })\n";
    let old = "local Gone = gg.component(\"Gone\")\nreturn { by = 1 }\n";
    let applied = [("a-foe.luau", foe), ("ally.luau", ally), ("lib.luau", old)];
    let files = [
        ("a-foe.luau", ""),
        ("ally.luau", ally),
        ("lib.luau", "return { by = 2 }\n"),
    ];
    let (ally, refused) = (vec!["Ally".to_owned()], vec!["script.bad".to_owned()]);
    assert_eq!(restored(&applied, &files), (ally, refused));

    let module = "local function make() return gg.declare(\"Foe\", {}) end\n";
    let edited = format!("{module}local more = 1\n");
    for now in [module, &edited] {
        let files = [("a-foe.luau", now), ("ally.luau", ""), ("lib.luau", "")];
        let loaded = restored(&[("a-foe.luau", module)], &files);
        assert_eq!(loaded, (Vec::new(), Vec::new()), "{now}");
    }
}

/// A restore that takes a module's text from its snapshot runs again each module that required the
/// file's text. So the script runs on the snapshot's module, and what it keeps of that module is
/// checked against the text that made it.
#[test]
fn a_restore_runs_again_what_required_a_module_it_takes_from_the_snapshot() {
    let dir = Scratch::new("luau-module-restore-again");
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(&scripts).expect("a directory");
    // The file's `step` is function 0 of `b.luau`. The snapshot's function 0 is a counter's body,
    // which assigns the `n` its closure holds.
    let file = "return { step = function(steps) return steps + 1 end }\n";
    let snapshot = "local function counter()\nlocal n = 0\n\
            return function() n += 1 return n end\nend\n\
            return { step = function(steps) return steps + 100 end, counter = counter }\n";
    let stepped = "local A = require(\"./a\")\n\
            local _B = require(\"./b\")\n\
            local Mover = gg.component(\"Mover\")\n\
            local Stepped = gg.declare(\"Stepped\", {})\n\
            function Stepped.tick(entity, dt)\n\
                entity[Mover.steps] = A.step(entity[Mover.steps])\n\
            end\n\
            return Stepped\n";
    let a = "local B = require(\"./b\")\nreturn { step = B.step }\n";
    fs::write(scripts.join("a.luau"), a).expect("written");
    fs::write(scripts.join("b.luau"), file).expect("written");
    // Runs both modules from their files, then fails.
    let broken = "local _A = require(\"./a\")\nlocal _B = require(\"./b\")\nerror(\"broken\")\n";
    fs::write(scripts.join("stepped.luau"), broken).expect("written");
    let (mut cx, _) = loaded(&dir, &[]);
    let applied = [("b", snapshot), ("stepped", stepped)];
    let applied = applied.map(|(name, text)| (format!("scripts/{name}.luau"), text.to_owned()));
    cx.script.hosts.keep(&applied);
    let mut host = Scripts::new().expect("Luau starts");
    let loaded = host.load(&mut cx, scripts.join("stepped.luau"));
    cx.script.hosts.keep(&[]);
    loaded.expect("loaded as the snapshot held it");
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Stepped").expect("added");
    host.run(cx.world_mut());
    let steps = cx.world().get::<Mover>(mover).expect("a mover").steps;
    assert_eq!(steps, 100, "the snapshot's module");
}

/// A restore that takes a module's text from its snapshot keeps no closure of the file's text.
///
/// The script keeps a counter that `b.luau`'s `make` makes. The file's counter assigns the `n` it
/// holds, which no world keeps, and would count 1, 2, 3. The snapshot's holds nothing and reads 1.
/// Function 0 of each text is its counter, so a check against the snapshot's text alone would let
/// the file's counter through.
#[test]
fn a_restore_keeps_no_closure_of_a_module_s_replaced_text() {
    let dir = Scratch::new("luau-module-restore-closure");
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(&scripts).expect("a directory");
    let file = "local function make()\nlocal n = 0\n\
            return function() n += 1 return n end\nend\n\
            return { make = make }\n";
    let snapshot = "local function make()\nreturn function() return 1 end\nend\n\
            return { make = make }\n";
    let counted = "local A = require(\"./a\")\n\
            local _B = require(\"./b\")\n\
            local count = A.make()\n\
            local Mover = gg.component(\"Mover\")\n\
            local Counted = gg.declare(\"Counted\", {})\n\
            function Counted.tick(entity, dt)\n\
                entity[Mover.steps] = count()\n\
            end\n\
            return Counted\n";
    let a = "local B = require(\"./b\")\nreturn { make = B.make }\n";
    fs::write(scripts.join("a.luau"), a).expect("written");
    fs::write(scripts.join("b.luau"), file).expect("written");
    // Runs both modules from their files, then fails.
    let broken = "local _A = require(\"./a\")\nlocal _B = require(\"./b\")\nerror(\"broken\")\n";
    fs::write(scripts.join("counted.luau"), broken).expect("written");
    let (mut cx, _) = loaded(&dir, &[]);
    let applied = [("b", snapshot), ("counted", counted)];
    let applied = applied.map(|(name, text)| (format!("scripts/{name}.luau"), text.to_owned()));
    cx.script.hosts.keep(&applied);
    let mut host = Scripts::new().expect("Luau starts");
    let restored = host.load(&mut cx, scripts.join("counted.luau"));
    cx.script.hosts.keep(&[]);
    restored.expect("loaded as the snapshot held it");
    let mover = cx.world_mut().spawn(Mover::new());
    cx.world_mut().add_default(mover, "Counted").expect("added");
    for _ in 0..3 {
        host.run(cx.world_mut());
    }
    let steps = cx.world().get::<Mover>(mover).expect("a mover").steps;
    assert_eq!(steps, 1, "the snapshot's counter");
}

/// Reads and writes a mover's string and enum, and keeps strings of its own.
const MOOD: &str = r#"
local Mover = gg.component("Mover")
local Mood = gg.declare("Mood", { mood = "idle", seen = "" })

function Mood.tick(entity)
    entity[Mood.seen] = entity[Mover.label] .. "/" .. entity[Mover.gait]
    entity[Mover.label] = "moved"
    entity[Mover.gait] = "Run"
    entity[Mood.mood] = if entity[Mood.mood] == "idle" then "glad" else "idle"
end

return Mood
"#;

/// A script reaches a string field and an enum's variant by name, and declares strings of its own,
/// which the world copies and hashes like a Rust type's.
#[test]
fn a_script_reaches_strings_and_enums_by_name_and_keeps_strings_of_its_own() {
    let mut world = World::default();
    world.register::<Mover>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    host.load(&mut world, "scripts/mood.luau", MOOD.to_owned())
        .expect("loads");
    assert_eq!(
        default(&world, "Mood", "mood"),
        Some(Value::String("idle".to_owned()))
    );
    let mut mover = Mover::new();
    mover.label = "start".to_owned();
    let entity = world.spawn(mover);
    world.add_default(entity, "Mood").expect("added");
    host.run(&mut world);
    let moved = world.get::<Mover>(entity).expect("a mover");
    assert_eq!((moved.label.as_str(), moved.gait), ("moved", Tempo::Run));
    let field = |world: &World, name| world.get_field(entity, "Mood", name).expect("a field");
    assert_eq!(
        field(&world, "seen"),
        Value::String("start/Walk".to_owned())
    );
    assert_eq!(field(&world, "mood"), Value::String("glad".to_owned()));
    let copy = world.clone();
    host.run(&mut world);
    assert_eq!(field(&copy, "mood"), Value::String("glad".to_owned()));
    assert_eq!(field(&world, "mood"), Value::String("idle".to_owned()));
    assert_ne!(
        copy.hash(),
        world.hash(),
        "the hash reads a declared string"
    );

    let mut tried = |text: &str| {
        let text = format!(
            "local M = gg.component(\"Mover\")\nlocal mover = gg.each(\"Mood\")[1]\n{text}"
        );
        let ran = called::<Lua_>(&mut host, &mut world, &text, ());
        let message = ran.as_ref().err().map(ToString::to_string);
        (code_of(&ran), message.unwrap_or_default())
    };
    let (code, message) = tried("mover[M.gait] = \"Gallop\"");
    assert_eq!(code, Some("reflect.no_variant"), "{message}");
    assert!(message.contains("Gallop"), "{message}");
    let (code, message) = tried("mover[M.label] = 3");
    assert_eq!(code, Some("reflect.wrong_kind"), "{message}");
    let (code, message) = tried("mover[M.gait] = true");
    assert_eq!(code, Some("reflect.wrong_kind"), "{message}");
    assert_eq!(
        world.get::<Mover>(entity).expect("a mover").gait,
        Tempo::Run
    );
}

/// Sends itself an event half a second on, beside one at once, and notes when each comes.
const TIMER: &str = r#"
local Timer = gg.declare("Timer", { ticks = 0, rang = 0, now = 0 })

function Timer.tick(entity)
    entity[Timer.ticks] = entity[Timer.ticks] + 1
    if entity[Timer.ticks] == 1 then
        gg.send(entity, "Ring", nil, { after = 0.5 })
        gg.send(entity, "Now")
    end
end

function Timer.received(entity, name)
    if name == "Ring" then
        entity[Timer.rang] = entity[Timer.ticks]
    else
        entity[Timer.now] = entity[Timer.ticks]
    end
end

return Timer
"#;

/// An event sent with `after` is received that many seconds of ticks later, and a snapshot of the
/// world's events keeps it while it waits.
#[test]
fn an_event_sent_with_a_delay_comes_that_many_ticks_later_and_a_snapshot_keeps_it() {
    use crate::ecs::{Events, Saved};

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    host.load(&mut world, "scripts/timer.luau", TIMER.to_owned())
        .expect("loads");
    let entity = world.spawn(());
    world.add_default(entity, "Timer").expect("added");
    let field = |world: &World, name| world.get_field(entity, "Timer", name).expect("a field");
    for pass in 1..=40 {
        world.take_player_input(&mut Vec::new());
        host.run(&mut world);
        if pass == 10 {
            let events = world.resource::<Events>().expect("events");
            let line = events.save(&world).expect("saved");
            assert!(line.contains("waiting"), "{line}");
            let loaded = Events::load(&line, &world).expect("loaded");
            world.insert_resource(loaded);
        }
    }
    // Received before the ticks of passes 2 and 33: 32 ticks are half a second.
    assert_eq!(field(&world, "now"), Value::F64(1.0));
    assert_eq!(field(&world, "rang"), Value::F64(32.0));

    for (options, code) in [
        ("{ later = 1 }", "script.bad_option"),
        ("{ after = -1 }", "script.bad_option"),
        ("{ after = \"soon\" }", "script.bad_option"),
        ("3", "script.bad_argument"),
    ] {
        let text = format!("gg.send(gg.each(\"Timer\")[1], \"X\", nil, {options})");
        let ran = called::<()>(&mut host, &mut world, &text, ());
        assert_eq!(code_of(&ran), Some(code), "{text}");
    }
}

/// A script gives an entity a sound that loops, and changes it, as docs/LUAU.md shows. What it
/// leaves out is as the sound's file holds it.
#[test]
fn a_script_gives_an_entity_a_sound_that_loops() {
    use crate::SoundLoop;

    let mut world = World::default();
    world.register::<SoundLoop>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    let text = r#"
        local SoundLoop = gg.component("SoundLoop")
        local entity = gg.spawn({ SoundLoop = { sound = "fire", volume = 0.5 } })
        assert(entity[SoundLoop.pitch] == 1)
        entity[SoundLoop.pitch] = 1.5
    "#;
    called::<()>(&mut host, &mut world, text, ()).expect("spawned");
    let loops: Vec<_> = world.query::<&SoundLoop>().cloned().collect();
    let fire = SoundLoop {
        volume: 0.5,
        pitch: 1.5,
        ..SoundLoop::of("fire")
    };
    assert_eq!(loops, [fire]);
}

/// Scripts queue sounds with their volume and pitch, music and the buses' volumes, for the run to
/// play once the tick has run. A mod needs no grant for them.
#[test]
fn a_script_queues_music_volumes_and_sounds_with_their_volume_and_pitch() {
    use std::time::Duration;

    use crate::audio::{Asked, Queue};
    use crate::grant::Grant;
    use crate::{Bus, SoundOptions};

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let text = r#"
        gg.play_sound("coin", nil, { volume = 0.5, pitch = 2 })
        gg.play_music("calm")
        gg.play_music("boss", 1.5)
        gg.set_volume("music", 0.25, 2)
        gg.set_volume("sounds", 0.75)
        gg.set_volume("interface", 0.5)
    "#;
    called::<()>(&mut host, &mut world, text, ()).expect("queued");
    let queue = world.resource::<Queue>().expect("a queue");
    let options = SoundOptions {
        volume: 0.5,
        pitch: 2.0,
    };
    let named: Vec<_> = queue.named_options().collect();
    assert_eq!(named, [("coin", options)]);
    let boss = (
        Asked::Named(Some("boss".into())),
        Duration::from_secs_f64(1.5),
    );
    assert_eq!(queue.music(), Some(&boss), "the tick's last");
    assert_eq!(queue.volume(Bus::Main), None);
    let music = Some((0.25, Duration::from_secs(2)));
    assert_eq!(queue.volume(Bus::Music), music);
    assert_eq!(queue.volume(Bus::Sounds), Some((0.75, Duration::ZERO)));
    assert_eq!(queue.volume(Bus::Interface), Some((0.5, Duration::ZERO)));
    for (text, code) in [
        (
            "gg.play_sound(\"coin\", nil, { pitch = 0 })",
            "script.bad_option",
        ),
        (
            "gg.play_sound(\"coin\", nil, { loud = 1 })",
            "script.bad_option",
        ),
        (
            "gg.play_sound(\"coin\", nil, { volume = 0 / 0 })",
            "script.bad_option",
        ),
        ("gg.play_sound(\"coin\", nil, 1)", "script.bad_argument"),
        ("gg.play_music(3)", "script.bad_argument"),
        ("gg.play_music(\"boss\", -1)", "script.bad_argument"),
        ("gg.set_volume(\"loud\", 1)", "script.bad_argument"),
        ("gg.set_volume(\"main\", 1 / 0)", "script.bad_argument"),
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some(code), "{text}");
    }
    let held = Held::new("dj".to_owned(), Grant::default());
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    called::<()>(&mut modded, &mut world, text, ()).expect("a mod needs no grant");
}

/// A script queues a rumble for a player, player 0 if it names none. A mod needs no grant for it.
#[test]
fn a_script_queues_a_rumble_for_a_player() {
    use std::time::Duration;

    use crate::Rumble;
    use crate::grant::Grant;
    use crate::rumble::Queue;

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let text = "gg.rumble(0.5, 1, 0.25)\ngg.rumble(1, 0, 2, 3)";
    called::<()>(&mut host, &mut world, text, ()).expect("queued");
    let rumble = |low, high, ms| Rumble {
        low,
        high,
        duration: Duration::from_millis(ms),
    };
    let both = [(0, rumble(0.5, 1.0, 250)), (3, rumble(1.0, 0.0, 2_000))];
    let queued = |world: &World| {
        world
            .resource::<Queue>()
            .expect("a queue")
            .queued()
            .to_vec()
    };
    assert_eq!(queued(&world), both);
    for text in [
        "gg.rumble()",
        "gg.rumble(1, 1)",
        "gg.rumble(\"hard\", 1, 1)",
        "gg.rumble(0 / 0, 1, 1)",
        "gg.rumble(1, 1 / 0, 1)",
        "gg.rumble(1, 1e300, 1)",
        "gg.rumble(1, 1, -1)",
        "gg.rumble(1, 1, 1 / 0)",
        "gg.rumble(1, 1, 1, -1)",
        "gg.rumble(1, 1, 1, \"me\")",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }
    assert_eq!(queued(&world), both, "a refused one queues nothing");
    let held = Held::new("shaker".to_owned(), Grant::default());
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    called::<()>(&mut modded, &mut world, text, ()).expect("a mod needs no grant");
    assert_eq!(queued(&world).len(), 4);
}

/// A script sets and reads the world's time scale, clamped as Rust's is. A refused set changes
/// nothing. A mod reads it freely, and sets it only with `write` of the whole world.
#[test]
fn a_script_sets_and_reads_the_time_scale_and_a_mod_sets_it_with_a_grant() {
    use crate::MAX_TIME_SCALE;
    use crate::grant::Grant;

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let text = "local was = gg.time_scale()\ngg.set_time_scale(0.25)\nreturn was";
    assert_eq!(
        called::<f64>(&mut host, &mut world, text, ()).expect("set"),
        1.0
    );
    assert_eq!(world.time_scale(), 0.25);
    let text = "gg.set_time_scale(100)\nreturn gg.time_scale()";
    let clamped = called::<f64>(&mut host, &mut world, text, ()).expect("set");
    assert_eq!(clamped, f64::from(MAX_TIME_SCALE));
    for text in [
        "gg.set_time_scale(\"fast\")",
        "gg.set_time_scale(0 / 0)",
        "gg.set_time_scale()",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }
    assert_eq!(
        world.time_scale(),
        MAX_TIME_SCALE,
        "refused sets change nothing"
    );

    let held = Held::new("slow".to_owned(), Grant::default());
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let ran = called::<()>(&mut modded, &mut world, "gg.set_time_scale(0.5)", ());
    assert_eq!(code_of(&ran), Some("mod.ungranted"));
    let read = called::<f64>(&mut modded, &mut world, "return gg.time_scale()", ());
    assert_eq!(read.expect("read"), f64::from(MAX_TIME_SCALE));
    let grant = Grant::parse(["write"]).expect("a grant");
    let held = Held::new("slow".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    called::<()>(&mut modded, &mut world, "gg.set_time_scale(0.5)", ()).expect("granted");
    assert_eq!(world.time_scale(), 0.5);
}

/// A script teleports an entity: it jumps to its new place, turned and sized as it was. A refused
/// call changes nothing. A mod needs `write:Transform`.
#[test]
fn a_script_teleports_an_entity_and_a_mod_needs_its_grant() {
    use crate::grant::Grant;

    let mut world = World::default();
    let was = Transform::from_xyz(1.0, 2.0, 3.0).with_rotation(Quat::from_rotation_z(0.5));
    let [placed, still, bare] = [world.spawn(was), world.spawn(was), world.spawn(())];
    let run = |host: &mut Host, world: &mut World, text: &str| {
        let globals = host.lua.globals();
        for (name, entity) in [("placed", placed), ("still", still), ("bare", bare)] {
            (globals.raw_set(name, handle(entity.to_bits()))).expect("a global");
        }
        called::<()>(host, world, text, ())
    };
    let mut host = Host::new(None).expect("Luau starts");
    let there = "gg.teleport(placed, vector.create(7, 8, 9))";
    run(&mut host, &mut world, there).expect("teleported");
    let to = Transform {
        translation: DVec3::new(7.0, 8.0, 9.0),
        ..was
    };
    assert_eq!(world.get::<Transform>(placed), Some(&to));
    for (text, code) in [
        ("gg.teleport(still)", "script.bad_argument"),
        (
            "gg.teleport(vector.zero, vector.zero)",
            "script.bad_argument",
        ),
        (
            "gg.teleport(bare, vector.zero)",
            "reflect.missing_component",
        ),
        ("gg.teleport(gg.entity, vector.zero)", "ecs.no_entity"),
    ] {
        let ran = run(&mut host, &mut world, text);
        assert_eq!(code_of(&ran), Some(code), "{text}");
    }
    assert_eq!(world.get::<Transform>(still), Some(&was));
    assert_eq!(
        [placed, still].map(|entity| world.jumped(entity)),
        [true, false]
    );

    for (grant, code) in [
        (&[][..], Some("mod.ungranted")),
        (&["write:Transform"], None),
    ] {
        let grant = Grant::parse(grant.iter().copied()).expect("a grant");
        let held = Held::new("door".to_owned(), grant);
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        let ran = run(&mut modded, &mut world, "gg.teleport(still, vector.zero)");
        assert_eq!(code_of(&ran), code);
    }
    assert_eq!(
        world.get::<Transform>(still).expect("alive").translation,
        DVec3::ZERO
    );
}

/// A script reads the world's clock and sets it on to the next morning; nil and false without a
/// clock. A mod reads it with `read:Clock` and sets it with `write:Clock`.
#[test]
fn a_script_reads_and_sets_the_clock_and_a_mod_needs_its_grants() {
    use crate::grant::Grant;
    use crate::{Clock, Daylight};
    use gg_core::math::Vec4;

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let none = "return gg.clock() == nil, gg.set_clock(2, 6)";
    let ran = called::<(bool, bool)>(&mut host, &mut world, none, ()).expect("ran");
    assert_eq!(ran, (true, false));
    let mut clock = Clock {
        daylight: vec![Daylight {
            hour: 0.0,
            color: Vec4::new(0.5, 0.4, 0.3, 1.0),
        }],
        ..Clock::default()
    };
    clock.set(9, 21.75);
    world.spawn(clock);
    let read = "local c = gg.clock()\n\
                return c.day, c.hour, c.minute, c.hours, c.weekday, c.season, c.day_of_season, \
                c.daylight.y";
    let ran =
        called::<(u32, u32, u32, f64, String, String, u32, f32)>(&mut host, &mut world, read, ());
    let ran = ran.expect("read");
    assert_eq!(
        ran,
        (
            9,
            21,
            45,
            21.75,
            "Tuesday".to_owned(),
            "Spring".to_owned(),
            9,
            0.4
        )
    );
    let sleep = "return gg.set_clock(gg.clock().day + 1, 6, 30)";
    assert!(called::<bool>(&mut host, &mut world, sleep, ()).expect("set"));
    let clock = world.clock().expect("a clock");
    assert_eq!((clock.day, clock.minute), (10, 390.0));
    for text in [
        "gg.set_clock(0, 6)",
        "gg.set_clock(1.5, 6)",
        "gg.set_clock(2, \"six\")",
        "gg.set_clock(2, 1 / 0)",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }

    let held = Held::new("almanac".to_owned(), Grant::default());
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let ran = called::<()>(&mut modded, &mut world, "gg.clock()", ());
    assert_eq!(code_of(&ran), Some("mod.ungranted"));
    let grant = Grant::parse(["read:Clock"]).expect("a grant");
    let held = Held::new("almanac".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let day = called::<u32>(&mut modded, &mut world, "return gg.clock().day", ()).expect("read");
    assert_eq!(day, 10);
    let ran = called::<bool>(&mut modded, &mut world, "return gg.set_clock(1, 0)", ());
    assert_eq!(code_of(&ran), Some("mod.ungranted"));
}

/// `gg.srgb` and `gg.hex` give the linear colors Rust's `math::srgb` and `math::hex` do, a chunk
/// included. Text that isn't a hex color, and a channel that isn't a number, are refused.
#[test]
fn a_script_makes_linear_colors_from_srgb_and_hex() {
    use gg_core::math::{Vec4, hex, srgb};
    use mlua::Vector;

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let text = "return gg.srgb(1, 0.5, 0), gg.srgb(1, 0.5, 0, 0.5), gg.hex(\"#ffd93380\")";
    let made = called::<(Vector, Vector, Vector)>(&mut host, &mut world, text, ()).expect("made");
    let made = [made.0, made.1, made.2].map(|v| Vec4::new(v.x(), v.y(), v.z(), v.w()));
    let expected = [
        srgb(1.0, 0.5, 0.0, 1.0),
        srgb(1.0, 0.5, 0.0, 0.5),
        hex("#ffd93380").expect("a color"),
    ];
    assert_eq!(made, expected);
    for text in [
        "gg.hex(\"ffd933\")",
        "gg.hex(\"#ffd93\")",
        "gg.hex(\"#ffd9zz\")",
        "gg.hex(3)",
        "gg.srgb(1, \"half\", 0)",
        "gg.srgb(1, 0)",
        "gg.srgb(1, 0, 0, true)",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }
    let chunk = "local GOLD = gg.hex(\"#ffd933\")\nlocal C = gg.declare(\"C\", {})\n\
                 function C.tick(entity)\n    print(GOLD)\nend\nreturn C\n";
    host.load(&mut world, "scripts/c.luau", chunk.to_owned())
        .expect("a chunk makes colors");
}

/// `gg.tile_at` and `gg.tile_middle` go between a point and its tile as a tile world counts them,
/// rows down from y 0, in a chunk and a mod with no grant too. A tile that isn't whole is refused.
#[test]
fn a_script_goes_between_points_and_tiles() {
    use crate::grant::Grant;
    use mlua::Vector;

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let text = "local c, r = gg.tile_at(vector.create(3.25, -4.75, 9))\n\
                local e, f = gg.tile_at(vector.create(-0.5, 0.5, 0))\n\
                return c, r, e, f, gg.tile_middle(c, r), gg.tile_at(vector.create(0/0, 0, 0))";
    type Read = (f64, f64, f64, f64, Vector, Option<f64>);
    let (c, r, e, f, middle, nan) = called::<Read>(&mut host, &mut world, text, ()).expect("read");
    assert_eq!((c, r, e, f, nan), (3.0, 4.0, -1.0, -1.0, None));
    assert_eq!([middle.x(), middle.y(), middle.z()], [3.5, -4.5, 0.0]);
    for text in [
        "gg.tile_middle(1.5, 0)",
        "gg.tile_middle(0, \"2\")",
        "gg.tile_middle(0)",
        "gg.tile_middle(2^60, 0)",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }
    let chunk = "local MIDDLE = gg.tile_middle(gg.tile_at(vector.create(1, 1, 0)))\n\
                 local C = gg.declare(\"C\", {})\nfunction C.tick(entity)\n    print(MIDDLE)\nend\n\
                 return C\n";
    host.load(&mut world, "scripts/c.luau", chunk.to_owned())
        .expect("a chunk goes between them");
    let held = Held::new("grantless".to_owned(), Grant::default());
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let text = "return gg.tile_middle(gg.tile_at(vector.create(1, 1, 0)))";
    called::<Vector>(&mut modded, &mut world, text, ()).expect("no grant needed");
}

/// A script's saves outlive the run: the run writes them once the tick has run, and the next run
/// reads them back. `gg.quit` ends the run. A mod needs a grant for both.
#[cfg(feature = "dev")]
#[test]
fn a_script_s_saves_reach_the_next_run_and_its_quit_ends_this_one() {
    use crate::grant::Grant;

    type Read = (f64, String, f64, f64, f64, bool, Lua_);

    let dir = Scratch::new("luau-saves");
    let mut cx = Context::seeded(1);
    cx.keep_state_in(dir.0.clone());
    let mut host = Host::new(None).expect("Luau starts");
    let text = r#"
        gg.save("best", {
            score = 42,
            name = "Ada",
            rotation = vector.create(0, 0, 0, 1),
            at = vector.create(1, 2, 3),
            levels = { 1, 2, 3 },
            options = { music = true },
        })
    "#;
    called::<()>(&mut host, cx.world_mut(), text, ()).expect("saved");
    let read = r#"
        local best = gg.load("best")
        assert(best.rotation.w == 1 and best.at.w == 0)
        return best.score, best.name, best.at.z, best.levels[2], #best.levels,
            best.options.music, gg.load("none")
    "#;
    let check = |read: Read| {
        let (score, name, z, second, levels, music, none) = read;
        let expected = (42.0, "Ada".to_owned(), 3.0, 2.0, 3.0, true);
        assert_eq!((score, name, z, second, levels, music), expected);
        assert!(none.is_nil(), "nothing saved as `none`");
    };
    check(called::<Read>(&mut host, cx.world_mut(), read, ()).expect("loaded"));
    let file = dir.0.join(saves::FILE);
    assert!(!file.exists(), "written once the tick has run");
    cx.play_queued();
    assert!(file.exists(), "written");
    assert!(!cx.exiting());

    let mut next = Context::seeded(2);
    next.keep_state_in(dir.0.clone());
    next.read_script_saves();
    let loaded = called::<Read>(&mut host, next.world_mut(), read, ());
    check(loaded.expect("loaded in the next run"));

    called::<()>(&mut host, cx.world_mut(), "gg.quit()", ()).expect("asked");
    cx.play_queued();
    assert!(cx.exiting(), "quit once the tick has run");

    let deep = "gg.save(\"x\", { a = { b = { c = { d = { e = { f = { g = { h = {} } } } } } } } })";
    for (text, code) in [
        ("gg.save(\"\", {})", "script.bad_argument"),
        ("gg.save(\"x\", 3)", "script.bad_argument"),
        ("gg.save(\"x\", { f = print })", "script.bad_argument"),
        ("gg.save(\"x\", { [true] = 1 })", "script.bad_argument"),
        (deep, "script.bad_argument"),
        ("return gg.load(3)", "script.bad_argument"),
    ] {
        let ran = called::<Lua_>(&mut host, cx.world_mut(), text, ());
        assert_eq!(code_of(&ran), Some(code), "{text}");
    }

    let grant = Grant::parse(["read:Name"]).expect("a grant");
    let held = Held::new("thief".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    for text in [
        "gg.save(\"x\", {})",
        "return gg.load(\"best\")",
        "gg.quit()",
        "gg.open_level(\"scenes/next.ron\")",
        "gg.restart_level()",
        "gg.leave_level()",
        "gg.roll_credits()",
        "gg.unlock_level(\"scenes/next.ron\")",
        "gg.set_unsaved(true)",
    ] {
        let ran = called::<Lua_>(&mut modded, cx.world_mut(), text, ());
        assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}");
    }

    // A file that doesn't read warns, and the run starts without saves. It isn't written over.
    fs::write(&file, "not saves").expect("written");
    let logged = crate::testing::logged();
    let mut broken = Context::seeded(3);
    broken.keep_state_in(dir.0.clone());
    broken.read_script_saves();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["script.bad_saves"]);
    let none = called::<Lua_>(
        &mut host,
        broken.world_mut(),
        "return gg.load(\"best\")",
        (),
    );
    assert!(none.expect("loaded").is_nil());
    let saves = |cx: &mut Context, host: &mut Host, score: u32| {
        let text = format!("gg.save(\"best\", {{ score = {score} }})");
        called::<()>(host, cx.world_mut(), &text, ()).expect("saved");
        cx.play_queued();
    };
    saves(&mut broken, &mut host, 7);
    let aside = dir.0.join("scripts.saves.unread");
    assert_eq!(fs::read_to_string(aside).expect("kept"), "not saves");

    // Once a run saved over saves it had read, those are there if the file is damaged.
    let mut run = |seed| {
        let mut cx = Context::seeded(seed);
        cx.keep_state_in(dir.0.clone());
        cx.read_script_saves();
        let score = "local best = gg.load(\"best\") return best and best.score";
        let score = called::<Option<f64>>(&mut host, cx.world_mut(), score, ());
        saves(&mut cx, &mut host, 8);
        score.expect("loaded")
    };
    assert_eq!(run(4), Some(7.0));
    fs::write(&file, "torn").expect("written");
    assert_eq!(run(5), Some(7.0), "the backup's");
    assert_eq!(run(6), Some(8.0));
}

/// A script asks the front end for a level, its restart, the menu and the credits, and says what's
/// unsaved, like Rust's ticks. The last ask counts.
#[test]
fn a_script_takes_the_player_elsewhere() {
    use crate::asks::{Asks, Goes};
    let mut cx = Context::seeded(3);
    let mut host = Host::new(None).expect("Luau starts");
    for (text, goes) in [
        (
            "gg.leave_level() gg.open_level(\"scenes/next.ron\")",
            Goes::Level("scenes/next.ron".to_owned()),
        ),
        ("gg.restart_level()", Goes::Restart),
        ("gg.leave_level()", Goes::Menu),
        ("gg.roll_credits()", Goes::Credits),
    ] {
        called::<()>(&mut host, cx.world_mut(), text, ()).expect("asked");
        let goes = Some((0, goes));
        let asked = Asks {
            goes,
            ..Asks::default()
        };
        assert_eq!(cx.world_mut().take_asks(), asked, "{text}");
    }
    for unsaved in [true, false] {
        let text = format!("gg.set_unsaved({unsaved})");
        called::<()>(&mut host, cx.world_mut(), &text, ()).expect("said");
        cx.play_queued();
        assert_eq!(cx.unsaved(), unsaved);
    }
    // Each level once, and no more than a tick may.
    let text = "for _ = 1, 2 do for at = 1, 300 do gg.unlock_level(\"scenes/\" .. at) end end";
    called::<()>(&mut host, cx.world_mut(), text, ()).expect("unlocked");
    let unlocks = cx.world_mut().take_asks().unlocks;
    assert_eq!((unlocks.len(), &*unlocks[255]), (256, "scenes/256"));
    for text in ["gg.open_level(1)", "gg.unlock_level(1)", "gg.set_unsaved()"] {
        let ran = called::<()>(&mut host, cx.world_mut(), text, ());
        assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
    }
}

/// A chunk neither saves, loads nor quits, nor plays music, sets a volume, shakes a gamepad or
/// teleports.
#[test]
fn a_chunk_neither_saves_loads_quits_nor_plays_music() {
    for (name, call) in [
        ("save", "gg.save(\"x\", {})"),
        ("load", "gg.load(\"x\")"),
        ("quit", "gg.quit()"),
        ("level", "gg.open_level(\"x\")"),
        ("unlock", "gg.unlock_level(\"x\")"),
        ("unsaved", "gg.set_unsaved(true)"),
        ("music", "gg.play_music(\"x\")"),
        ("volume", "gg.set_volume(\"main\", 1)"),
        ("rumble", "gg.rumble(1, 1, 1)"),
        ("time-scale", "gg.set_time_scale(1)"),
        ("time-scale-read", "gg.time_scale()"),
        ("teleport", "gg.teleport(gg.entity, vector.zero)"),
    ] {
        let text = format!("local C = gg.declare(\"C\", {{}})\n{call}\nreturn C\n");
        assert_eq!(refused(name, &text).code(), "script.loading", "{call}");
    }
}

/// `gg.strike` hits the swarmers in a circle and says how many, and `gg.nearest_swarmer` finds
/// the nearest. A bad number is refused, and a mod needs a grant for each.
#[test]
fn a_script_strikes_swarmers_and_finds_the_nearest() {
    use crate::grant::Grant;
    use crate::{Swarmer2D, Transform};

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let swarmer = |world: &mut World, x: f64| {
        let swarmer = Swarmer2D {
            health: 3,
            ..Swarmer2D::default()
        };
        world.spawn((Transform::from_xyz(x, 0.0, 0.0), swarmer))
    };
    let near = swarmer(&mut world, 1.0);
    let far = swarmer(&mut world, 4.0);
    let text = "return gg.strike(vector.create(0, 0, 0), 2, 2), \
                gg.nearest_swarmer(vector.create(5, 0, 0))";
    let (struck, found) = called::<(u32, Lua_)>(&mut host, &mut world, text, ()).expect("struck");
    assert_eq!(struck, 1);
    let health = |world: &World, entity| world.get::<Swarmer2D>(entity).map(|s| s.health);
    assert_eq!(health(&world, near), Some(1));
    assert_eq!(health(&world, far), Some(3));
    let found = found.as_light_userdata().map(super::fields::bits);
    assert_eq!(found, Some(far.to_bits()));
    let none = "return gg.nearest_swarmer(vector.create(0, 0, 0), 0.5)";
    let none = called::<Lua_>(&mut host, &mut world, none, ()).expect("found");
    assert!(none.is_nil());
    for text in [
        "gg.strike(vector.create(0, 0, 0), -1, 1)",
        "gg.strike(vector.create(0, 0, 0), 1, 0 / 0)",
        "gg.strike(vector.create(0, 0, 0), \"wide\", 1)",
    ] {
        let ran = called::<()>(&mut host, &mut world, text, ());
        assert!(ran.is_err(), "{text}");
    }
    let ran = called::<()>(
        &mut host,
        &mut world,
        "gg.strike(vector.create(0, 0, 0), -1, 1)",
        (),
    );
    assert_eq!(code_of(&ran), Some("script.bad_argument"));

    let grant = Grant::parse(["read:Swarmer2D"]).expect("a grant");
    let held = Held::new("aimer".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    let aim = "return gg.nearest_swarmer(vector.create(0, 0, 0))";
    let aimed = called::<Lua_>(&mut modded, &mut world, aim, ()).expect("granted");
    assert!(aimed.as_light_userdata().is_some());
    let strike = "return gg.strike(vector.create(0, 0, 0), 9, 1)";
    let ran = called::<u32>(&mut modded, &mut world, strike, ());
    assert_eq!(code_of(&ran), Some("mod.ungranted"));
    assert_eq!(health(&world, near), Some(1), "a refused strike hits none");
}

/// A game's VM holds at most 1 GiB, as a mod's holds its 64 MiB, so a script allocating without end
/// can't take the process's memory. A tick past the limit fails as a script error, and the next
/// tick goes on.
///
/// A small limit stands in for the game's here, so the test allocates little.
#[test]
fn a_game_s_script_past_its_vm_s_memory_fails_and_the_next_tick_goes_on() {
    let mut host = Host::new(None).expect("Luau starts");
    // Setting a limit gives back the one the VM was made with.
    let made_with = host.lua.set_memory_limit(1 << 30).expect("a limit");
    assert_eq!(made_with, 1 << 30, "the game's VM's limit");
    host.limit_memory(8 << 20);
    let logged = crate::testing::logged();
    let mut world = World::default();
    let text = "local Grow = gg.declare(\"Grow\", { megabytes = 0, ticks = 0 })\n\
        function Grow.tick(entity, dt)\n\
            local held = {}\n\
            for i = 1, entity[Grow.megabytes] do held[i] = string.rep(\"x\", 1048576) end\n\
            entity[Grow.ticks] = entity[Grow.ticks] + 1\n\
        end\n\
        return Grow\n";
    host.load(&mut world, "scripts/grow.luau", text.to_owned())
        .expect("loads");
    let grower = world.spawn(());
    world.add_default(grower, "Grow").expect("added");
    let ticks = |world: &World| world.get_field(grower, "Grow", "ticks").expect("a field");
    let megabytes = |world: &mut World, megabytes: f64| {
        let megabytes = Value::F64(megabytes);
        (world.set_field(grower, "Grow", "megabytes", &megabytes)).expect("set");
    };
    megabytes(&mut world, 16.0);
    host.run(&mut world);
    assert_eq!(ticks(&world), Value::F64(0.0), "the tick past it failed");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["script.error"]);
    assert!(
        host.lua.used_memory() <= 8 << 20,
        "{}",
        host.lua.used_memory()
    );
    megabytes(&mut world, 2.0);
    host.run(&mut world);
    host.run(&mut world);
    assert_eq!(ticks(&world), Value::F64(2.0), "the ticks after went on");
}

/// Runs a tick of an entity, as `charges_last_about_a_loop_s_budget`'s `ticked` does. The tick
/// runs `setup`, then gives `args` to a function whose loop does `work` once a turn, up to `turns`,
/// counting each turn in the entity's field `n` as it starts.
///
/// Returns the turns counted, what the tick left of its budget, and the codes it logged.
fn ran_out(setup: &str, args: &str, work: &str, turns: u32) -> (f64, u32, Vec<String>) {
    let text = format!(
        "local Measured = gg.declare(\"Measured\", {{ n = 0 }})\n\
         function Measured.tick(entity, dt)\n\
         {setup}\n\
         local function turns(...)\n\
         for _ = 1, {turns} do\n\
         entity[Measured.n] += 1\n\
         {work}\n\
         end\n\
         end\n\
         turns({args})\n\
         end\n\
         return Measured"
    );
    let logged = crate::testing::logged();
    let mut host = Host::new(None).expect("Luau starts");
    host.limit_budget();
    let mut world = World::default();
    host.load(&mut world, "measured.luau", text).expect("loads");
    let entity = world.spawn(());
    world.add_default(entity, "Measured").expect("added");
    host.run(&mut world);
    let n = match world.get_field(entity, "Measured", "n") {
        Ok(Value::F64(n)) => n,
        other => panic!("`n` is a number: {other:?}"),
    };
    let codes = logged.codes.try_iter().collect();
    (n, host.shared.budget.get(), codes)
}

/// Luau's own work pays from the budget by its size, so a loop of it fails past the budget soon, as
/// one that never ends does: walks of a table's room, a copy of one, comparisons, conversions and
/// joins of long strings, `...` given again, straight-line code, caught errors and the calls they
/// unwind, rehashes, `__index` and `__newindex` chains, and a `utf8.codes` iterator's place given
/// as digits. So do the engine's walks of a table's room.
///
/// Each case's tick fails past its budget within a quarter of its turns. Where Luau's work cost an
/// interrupt or two at any size, and the engine's walks paid only for their pairs, each tick ran
/// all its turns with most of its budget left. Rehashes and chains in straight-line code, and
/// rehashes in one call of `table.move`, fail within a quarter of their lines or values.
#[test]
fn luau_s_own_work_pays_by_its_size() {
    let room = "local t = table.create(65536)";
    let alike = "local a = string.rep(\"x\", 1048576) .. \"a\"\n\
                 local b = string.rep(\"x\", 1048576) .. \"b\"";
    let digits = "local s = string.rep(\"1\", 65536)";
    let values = "local t = table.create(16384, 1)\nlocal function g(...) end";
    let statements = format!("local x = 0\n{}", "x += 1\n".repeat(8000));
    let big = format!("local function big()\n{statements}\nend");
    let empty = "local t = table.create(2000000)";
    let cases = [
        (
            "pairs' loop over a table's room",
            room,
            "",
            "for _ in pairs(t) do end",
            4000,
        ),
        (
            "`next` over a table's room",
            room,
            "",
            "local k = next(t)",
            4000,
        ),
        ("table.clear", room, "", "table.clear(t)", 4000),
        ("table.maxn", room, "", "local m = table.maxn(t)", 4000),
        (
            "table.clone",
            "local t = table.create(8192)",
            "",
            "local c = table.clone(t)",
            4000,
        ),
        // `rawequal` returns a boolean, which ends the walk at the first pair, here the last slot.
        (
            "table.foreach over a table's room",
            "local t = table.create(65536)\nt[65536] = true",
            "",
            "table.foreach(t, rawequal)",
            4000,
        ),
        // Each call of `none` interrupts at its return alone.
        (
            "table.foreach's calls",
            "local t = table.create(128, 0)\nlocal function none() end",
            "",
            "table.foreach(t, none)",
            6000,
        ),
        (
            "`<` of 1 MiB strings alike but last",
            alike,
            "",
            "local c = a < b",
            4000,
        ),
        ("tonumber", digits, "", "local x = tonumber(s)", 4000),
        (
            "arithmetic on a string",
            digits,
            "",
            "local x = s + 1",
            4000,
        ),
        (
            "`..` of long strings",
            "local s = string.rep(\"x\", 65536)",
            "",
            "local c = s .. s",
            4000,
        ),
        ("g(...)", values, "unpack(t)", "g(...)", 4000),
        (
            "math.max(...)",
            values,
            "unpack(t)",
            "local m = math.max(...)",
            4000,
        ),
        (
            "a loop's body of 8,000 statements",
            "",
            "",
            &statements,
            4000,
        ),
        ("a call of 8,000 statements", &big, "", "big()", 4000),
        ("pcall(error)", "", "", "pcall(error, \"x\")", 4000),
        // Each `__index` is a function, so each level is a C call the error unwinds past.
        (
            "an error caught 100 calls deep",
            "local t = setmetatable({}, { __index = function() error(\"x\") end })\n\
             for _ = 1, 99 do\n\
             local inner = t\n\
             t = setmetatable({}, { __index = function(_, k) return inner[k] end })\n\
             end\n\
             local function read() return t.x end",
            "",
            "pcall(read)",
            400,
        ),
        // Each turn's key finds no free slot in the hash part, so most rehash the table, which
        // scans its array part.
        (
            "a rehash of a table's room",
            "local t = table.create(65536, true)\nt.a, t.b, t.c = 1, 2, 3\nlocal k = 1000000",
            "",
            "t[k] = true t[k] = nil k += 1",
            4000,
        ),
        (
            "an `__index` chain of 99 tables",
            "local t = {}\nfor _ = 1, 99 do t = setmetatable({}, { __index = t }) end",
            "",
            "local v = t.missing",
            40000,
        ),
        (
            "a `__newindex` chain of 99 tables",
            "local t = {}\nfor _ = 1, 99 do t = setmetatable({}, { __newindex = t }) end",
            "",
            "t.x = 1",
            40000,
        ),
        (
            "utf8.codes' place given as digits",
            "local f, s = utf8.codes(\"\"), \"0.\" .. string.rep(\"1\", 65534)",
            "",
            "f(\"\", s)",
            4000,
        ),
        // The engine's check of a library function's integer converts digits before the function
        // runs, and refuses those of a number no platform casts alike.
        (
            "string.rep's count given as digits",
            digits,
            "",
            "pcall(string.rep, \"x\", s)",
            400,
        ),
        (
            "tonumber's base given as digits",
            digits,
            "",
            "pcall(tonumber, \"1\", s)",
            400,
        ),
        (
            "select's place given as digits",
            digits,
            "",
            "pcall(select, s)",
            400,
        ),
        (
            "string.format's %d given digits",
            digits,
            "",
            "pcall(string.format, \"%d\", s)",
            400,
        ),
        ("gg.send", empty, "", "gg.send(entity, \"e\", t)", 100),
        ("gg.save", empty, "", "gg.save(\"k\", t)", 100),
        ("gg.spawn", empty, "", "pcall(gg.spawn, { Big = t })", 100),
        (
            "gg.post_job",
            empty,
            "",
            "pcall(gg.post_job, 0, 0, 1, t)",
            100,
        ),
    ];
    let mut unpaid = Vec::new();
    for (name, setup, args, work, turns) in cases {
        let (n, left, codes) = ran_out(setup, args, work, turns);
        let past = codes == ["script.error"] && left == 0;
        if !past || n >= f64::from(turns / 4) {
            unpaid.push(format!(
                "{name}: {n} of {turns} turns, {left} left, {codes:?}"
            ));
        }
    }
    // Straight-line code, a line an operation, reaches no call, return or loop turn until its
    // chunk returns. So a read or write that owed for a rehash or a chain fails past the budget
    // itself, within a quarter of the lines. Where only a safepoint failed, each ran every line.
    let straight = [
        (
            "rehashes in straight-line code",
            "local t = table.create(65536, true)\nt.a, t.b, t.c = 1, 2, 3\nlocal k = 1000000",
            "t[k] = true t[k] = nil k += 1",
            4000,
        ),
        (
            "an `__index` chain of 99 tables in straight-line code",
            "local t = {}\nfor _ = 1, 99 do t = setmetatable({}, { __index = t }) end\nlocal v",
            "v = t.missing",
            40000,
        ),
    ];
    for (name, setup, line, lines) in straight {
        let first = setup.lines().count() + 1;
        let body = format!("{line}\n").repeat(lines);
        let text = format!("{setup}\n{body}return gg.declare(\"Measured\", {{}})");
        let mut host = Host::new(None).expect("Luau starts");
        host.limit_budget();
        let loaded = host.load(&mut World::default(), "straight.luau", text);
        let error = loaded.expect_err(name).to_string();
        // The line it failed at, as the error names it.
        let at = error
            .match_indices("straight.luau:")
            .find_map(|(at, found)| {
                let rest = &error[at + found.len()..];
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                rest[..digits].parse::<usize>().ok()
            });
        match at {
            Some(at) if error.contains("ran past its budget") && at - first < lines / 4 => {}
            _ => unpaid.push(format!("{name}: {lines} lines from line {first}: {error}")),
        }
    }
    // A library call that moves values inserts each, and reaches no call, return or loop turn
    // until it returns. Here most of its inserts put a nil in a new key of a full hash part, which
    // rehashes the table. So the move fails past the budget itself, before the value a quarter in
    // lands. Where only a safepoint failed, the call moved every value. Forward into another
    // table, and backward within one.
    let made = "local t = table.create(65536, true)\nt.a, t.b, t.c = 1, 2, 3\nreturn t";
    let moves = [
        (
            "table.move of nils into another table",
            "local t = ...\nlocal s = {}\ns[2000] = \"landed\"\ntable.move(s, 1, 8000, 1e8, t)",
            1e8 + 1999.0,
        ),
        (
            "table.move of nils within a table",
            "local t = ...\nt[1e8 + 6000] = \"landed\"\ntable.move(t, 1e8, 1e8 + 7999, 1e8 + 1)",
            1e8 + 6001.0,
        ),
    ];
    for (name, moving, quarter) in moves {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let t: mlua::Table = called(&mut host, &mut world, made, ()).expect(name);
        let moved = called::<()>(&mut host, &mut world, moving, t.clone());
        let landed = t.raw_get::<Option<String>>(quarter).expect("a value");
        match moved {
            Err(error) if error.to_string().contains("ran past its budget") && landed.is_none() => {
            }
            moved => unpaid.push(format!("{name}: {moved:?}, a quarter in {landed:?}")),
        }
    }
    assert!(unpaid.is_empty(), "{unpaid:#?}");
}

/// What a tick of `work` once spends past one of `other`, each as [`ran_out`] runs it.
fn paid_beside(setup: &str, args: &str, work: &str, other: &str) -> i64 {
    let left = |work: &str| {
        let (_, left, codes) = ran_out(setup, args, work, 1);
        assert!(codes.is_empty(), "{work}: {codes:?}");
        i64::from(left)
    };
    left(other) - left(work)
}

/// A library function's integer given as a string pays for each time it's converted, by its
/// bytes: by the engine's check of the integer, by the function's cost, and by Luau's function
/// itself, each 3 interrupts for 8 bytes. Where the engine's conversions were free, it paid once.
#[test]
fn digits_given_as_an_integer_pay_for_each_conversion() {
    let setup = "local digits, one = string.rep(\"0\", 65535) .. \"1\", 1";
    let paid = paid_beside(
        setup,
        "",
        "local s = string.sub(\"x\", digits)",
        "local s = string.sub(\"x\", one)",
    );
    assert_eq!(paid, 3 * (65_536 * 3 / 8));
}

/// `^` and `math.pow` pay past `+` for libm's `pow`: `LOP_POW`, `LOP_POWK`, `^=`, `TM_POW`
/// string-coerced powers, and `math.pow`, naming the exact line when `^` runs past budget.
#[test]
fn a_power_pays_past_a_sum() {
    // Matches `GG_POW_INTERRUPTS` in `vendor/luau0-src/luau/VM/src/ggcharge.h`.
    const POW_CHARGE: i64 = hooks::POW as i64;
    // Numbers the compiler doesn't know, or it would fold what they're raised or added to.
    let setup = "local s, x = string.rep(\"0\", 65535) .. \"1\", tonumber(\"1.5\")\n\
                 local y, v = x + 1, x";
    let paid = |power: &str, sum: &str| {
        let [power, sum] = [power, sum].map(|line| format!("{line}\n").repeat(1000));
        paid_beside(setup, "", &power, &sum)
    };
    assert_eq!(
        paid("v = x ^ y", "v = x + y"),
        1000 * POW_CHARGE,
        "of numbers"
    );
    assert_eq!(
        paid("v = x ^ 2.5", "v = x + 2.5"),
        1000 * POW_CHARGE,
        "of a constant"
    );
    assert_eq!(paid("v ^= y", "v += y"), 1000 * POW_CHARGE, "assigned");
    let strings = paid_beside(setup, "", "v = s ^ y", "v = s + y");
    assert_eq!(strings, POW_CHARGE, "of a string");
    let converted = paid_beside(setup, "", "v = s ^ y", "v = x ^ y");
    assert_eq!(converted, 65_536 * 3 / 8, "a string's conversion");
    assert_eq!(
        paid("v = math.pow(x, y)", "v = math.atan2(x, y)"),
        1000 * POW_CHARGE,
        "math.pow"
    );
    // Exact line number reported when `^` runs past budget.
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let script = "local x = tonumber(\"1.5\")\n\
                  local y = x + 1\n\
                  local v = x\n\
                  v = x ^ y\n\
                  return v";
    let err = called_within::<f64>(&mut host, &mut world, script, (), 10)
        .expect_err("runs past tight budget on line 4");
    let message = err.to_string();
    assert!(
        message.contains(":4:") && message.contains("ran past its budget"),
        "{message}"
    );
}

/// A table made of values given again, as `{...}` or `{f()}` makes it, pays for them twice, as a
/// call given `...` does: as `...` gives them, and as the table copies them, each 3 interrupts for
/// 16 values. Where the table's copy was free, it paid once.
#[test]
fn a_table_of_values_given_again_pays_for_its_copy() {
    let setup = "local t = table.create(16384, 1)";
    let paid = paid_beside(setup, "unpack(t)", "local c = {...}", "local c = {}");
    // The two bodies' code differs by three instructions, which their call and turn pay for.
    let copies = 2 * (16_384 * 3 / 16);
    assert!((copies..=copies + 4).contains(&paid), "{paid}");
}

/// Prints how long a budget of each kind of library and engine work lasts, beside one of
/// `while true do end`. The rates in [`hooks`] are set from it, in release:
/// `cargo test -p gg-engine --release --lib charges_last -- --ignored --nocapture`.
///
/// Each case loops a call until the budget runs out, each call a small part of it: as a chunk
/// loads, or in a tick for calls a chunk may not make. Each time is the least of three, because
/// others' work on the machine only slows a run.
#[test]
#[ignore = "a measure, for release builds"]
fn charges_last_about_a_loop_s_budget() {
    use crate::{TileWorld, Transform};
    use std::time::Instant;
    let budget = |body: &str| {
        let text = format!("{body}\nreturn gg.declare(\"Measured\", {{}})");
        let mut least = f64::MAX;
        for _ in 0..3 {
            let mut host = Host::new(None).expect("Luau starts");
            host.limit_budget();
            let mut world = World::default();
            let start = Instant::now();
            let loaded = host.load(&mut world, "measured.luau", text.clone());
            let took = start.elapsed().as_secs_f64();
            let error = loaded.expect_err("it runs past its budget").to_string();
            assert!(error.contains("ran past its budget"), "{body}: {error}");
            least = least.min(took);
        }
        least
    };
    // A tick of an entity on a tile world, whose ground is flat and open everywhere.
    let ticked = |body: &str| {
        let text = format!(
            "local Measured = gg.declare(\"Measured\", {{ text = \"\" }})\n\
             function Measured.tick(entity, dt)\n{body}\nend\nreturn Measured"
        );
        let mut least = f64::MAX;
        for _ in 0..3 {
            let logged = crate::testing::logged();
            let mut host = Host::new(None).expect("Luau starts");
            host.limit_budget();
            let mut world = World::default();
            host.load(&mut world, "measured.luau", text.clone())
                .expect("loads");
            let entity = world.spawn((Transform::IDENTITY, TileWorld::default()));
            world.add_default(entity, "Measured").expect("added");
            let start = Instant::now();
            host.run(&mut world);
            let took = start.elapsed().as_secs_f64();
            let codes: Vec<String> = logged.codes.try_iter().collect();
            assert_eq!(codes, ["script.error"], "{body}: it runs past its budget");
            least = least.min(took);
        }
        least
    };
    // Draws the next of a sequence of numbers in random order into `x`, in a chunk's own loop,
    // because a function may not assign a chunk's local.
    let shuffled = "local x = 1\n";
    let next = "x = (x * 1103515245 + 12345) % 2147483648";
    let lines = "local s = string.rep(string.rep(\"x\", 79) .. \"\\n\", 820)\n";
    let assignments = format!("local x = 0\n{}", "x += 1\n".repeat(4000));
    let powers = format!("local x = 1.5\n{}", "x ^= 1.0001\n".repeat(4000));
    let cases = [
        ("while true do end", "while true do end".to_owned()),
        (
            "FILLED: buffer.fill",
            "local b = buffer.create(1048576) while true do buffer.fill(b, 0, 7) end".to_owned(),
        ),
        (
            "FILLED: buffer.create",
            "while true do local b = buffer.create(1048576) end".to_owned(),
        ),
        (
            "COPIED: buffer.copy",
            "local a, b = buffer.create(1048576), buffer.create(1048576)\n\
             while true do buffer.copy(b, 0, a) end"
                .to_owned(),
        ),
        (
            "MADE: string.rep",
            "while true do local s = string.rep(\"x\", 1048576) end".to_owned(),
        ),
        (
            "MADE: buffer.tostring",
            "local b = buffer.create(1048576) while true do local s = buffer.tostring(b) end"
                .to_owned(),
        ),
        (
            "MADE: string.unpack's string",
            "local d = string.pack(\"s4\", string.rep(\"x\", 65536))\n\
             while true do local v = string.unpack(\"s4\", d) end"
                .to_owned(),
        ),
        (
            "READ: string.lower",
            "local s = string.rep(\"X\", 65536) while true do local t = s:lower() end".to_owned(),
        ),
        (
            "READ: utf8.len",
            "local s = string.rep(\"\\u{e9}\", 32768) while true do local n = utf8.len(s) end"
                .to_owned(),
        ),
        (
            "PARSED: string.pack",
            "while true do local s = string.pack(\"c65536\", \"\") end".to_owned(),
        ),
        (
            "PARSED: string.unpack's format",
            "local f = string.rep(\" \", 32768) while true do local n = string.unpack(f, \"\") end"
                .to_owned(),
        ),
        (
            "PARSED: string.split",
            "local s = string.rep(\"a\", 65536) while true do local t = s:split(\"b\") end"
                .to_owned(),
        ),
        (
            "STEPPED: a plain find of a byte",
            "local s = string.rep(\"a\", 65536) while true do local f = s:find(\"b\", 1, true) end"
                .to_owned(),
        ),
        (
            "STEPPED: a plain find of a period",
            "local s, p = string.rep(\"a\", 65536), string.rep(\"a\", 63) .. \"b\"\n\
             while true do local f = s:find(p, 1, true) end"
                .to_owned(),
        ),
        (
            "STEPPED: a find's pattern, read",
            "local p = string.rep(\"a\", 65536) while true do local f = (\"\"):find(p) end"
                .to_owned(),
        ),
        (
            "STEPPED: a set's end, scanned",
            "local p = \"[\" .. string.rep(\"a\", 65536) .. \"]\"\n\
             while true do local m = (\"\"):match(p) end"
                .to_owned(),
        ),
        (
            "STEPPED: string.split's pieces",
            "local s = string.rep(\"ab,\", 21845) while true do local t = s:split(\",\") end"
                .to_owned(),
        ),
        (
            "STEPPED: string.split by a period",
            "local s, p = string.rep(\"a\", 65536), string.rep(\"a\", 63) .. \"b\"\n\
             while true do local t = s:split(p) end"
                .to_owned(),
        ),
        (
            "STEPPED: a set over a text",
            "local s = string.rep(\"_\", 65536)\n\
             while true do local f = s:find(\"^[%a%d_]*$\") end"
                .to_owned(),
        ),
        (
            "STEPPED: a pattern's items",
            "local s, p = string.rep(\"a\", 4096), string.rep(\"a\", 256) .. \".b\"\n\
             while true do local f = s:find(p) end"
                .to_owned(),
        ),
        (
            "STEPPED: %b",
            "local s = string.rep(\"(\", 4096) while true do local f = s:find(\"%b()\") end"
                .to_owned(),
        ),
        (
            "STEPPED: a match to its end",
            "local s = string.rep(\"a\", 65536)\n\
             while true do local m = s:match(\"^a*()\") end"
                .to_owned(),
        ),
        (
            "STEPPED: a match's copy",
            "local s = string.rep(\"a\", 65536)\n\
             while true do local m = s:match(\".*\") end"
                .to_owned(),
        ),
        (
            "STEPPED: gsub copying",
            "local s = string.rep(\"a\", 65536) while true do local t = s:gsub(\"b\", \"x\") end"
                .to_owned(),
        ),
        (
            "STEPPED: gsub's replacement",
            "local s, r = string.rep(\"a\", 256), string.rep(\"%0\", 128)\n\
             while true do local t = s:gsub(\"\", r) end"
                .to_owned(),
        ),
        (
            "STEPPED: gsub's calls",
            "local s = string.rep(\"a\", 4096) while true do local t = s:gsub(\".\", tostring) end"
                .to_owned(),
        ),
        (
            "STEPPED: gsub's table",
            "local s, t = string.rep(\"a\", 4096), { a = \"b\" }\n\
             while true do local r = s:gsub(\".\", t) end"
                .to_owned(),
        ),
        (
            "STEPPED: lines by gmatch",
            format!("{lines}while true do for line in s:gmatch(\"[^\\n]+\") do end end"),
        ),
        (
            "SKIPPED: a utf8.codes step",
            "local s = string.rep(\"\\x80\", 65536) local f = utf8.codes(s)\n\
             while true do f(s, 1) end"
                .to_owned(),
        ),
        (
            "STEPPED: utf8.offset",
            "local s = \"a\" .. string.rep(\"\\x80\", 65536)\n\
             while true do local n = utf8.offset(s, 2) end"
                .to_owned(),
        ),
        (
            "ELEMENTS: table.move",
            "local a, b = table.create(65536, 1), table.create(65536, 0)\n\
             while true do table.move(a, 1, 65536, 1, b) end"
                .to_owned(),
        ),
        (
            "ELEMENTS: table.move within a hash",
            "local a, b = table.create(65536, 1), {}\n\
             table.move(a, 1, 65536, 1000001, b)\n\
             while true do table.move(a, 1, 65536, 1000001, b) end"
                .to_owned(),
        ),
        (
            "ELEMENTS: table.find",
            "local t = table.create(65536, 1) while true do local f = table.find(t, 2) end"
                .to_owned(),
        ),
        (
            "SLOTS: table.create",
            "while true do local t = table.create(65536, 1) end".to_owned(),
        ),
        (
            "COMPARED: numbers",
            format!(
                "{shuffled}local t = table.create(2000, 0)\n\
                 while true do for j = 1, 2000 do {next} t[j] = x end table.sort(t) end"
            ),
        ),
        (
            "SORTED: short strings",
            format!(
                "{shuffled}local t = {{}}\n\
                 for j = 1, 2000 do {next} t[j] = tostring(x) end\n\
                 local s = table.clone(t)\n\
                 while true do table.move(s, 1, 2000, 1, t) table.sort(t) end"
            ),
        ),
        (
            "SORTED: 4 KiB strings that differ early",
            format!(
                "{shuffled}local p, t = string.rep(\"x\", 4096), {{}}\n\
                 for j = 1, 2000 do {next} t[j] = x .. p end\n\
                 local s = table.clone(t)\n\
                 while true do table.move(s, 1, 2000, 1, t) table.sort(t) end"
            ),
        ),
        (
            "SORTED: strings in order",
            "local t = {} for j = 1, 2000 do t[j] = string.format(\"%05d\", j) end\n\
             while true do table.sort(t) end"
                .to_owned(),
        ),
        (
            "SORTED: alike strings",
            "local t = table.create(2000, string.rep(\"x\", 4096))\n\
             while true do table.sort(t) end"
                .to_owned(),
        ),
        (
            "STRING_COMPARED: 4 KiB strings",
            format!(
                "{shuffled}local p, t = string.rep(\"x\", 4096), {{}}\n\
                 for j = 1, 200 do {next} t[j] = p .. x end\n\
                 local s = table.clone(t)\n\
                 while true do table.move(s, 1, 200, 1, t) table.sort(t) end"
            ),
        ),
        (
            "STRING_COMPARED: 400 B strings",
            format!(
                "{shuffled}local p, t = string.rep(\"x\", 396), {{}}\n\
                 for j = 1, 2000 do {next} t[j] = p .. x % 10000 end\n\
                 local s = table.clone(t)\n\
                 while true do table.move(s, 1, 2000, 1, t) table.sort(t) end"
            ),
        ),
        (
            "ORDERED: a mixed list's comparisons",
            "local t = {} for j = 1, 2001 do t[j] = tostring(j) end t[900] = 1\n\
             while true do pcall(table.sort, t) end"
                .to_owned(),
        ),
        (
            "ORDERED: a mixed list's alike strings",
            "local t = table.create(2001, string.rep(\"x\", 4096)) t[900] = 1\n\
             while true do pcall(table.sort, t) end"
                .to_owned(),
        ),
        (
            "STEPPED: back-references",
            "local p = \"(a*)\" .. string.rep(\"%1\", 4096)\n\
             while true do local m = (\"x\"):match(p) end"
                .to_owned(),
        ),
        (
            "HANDLED: gg.component of 1 field",
            "local Wide = gg.declare(\"Wide\", { f = 0 })\n\
             while true do local w = gg.component(\"Wide\") end"
                .to_owned(),
        ),
        (
            "HANDLED: gg.component of 16 fields",
            "local t = {} for i = 1, 16 do t[\"f\" .. i] = 0 end\n\
             local Wide = gg.declare(\"Wide\", t)\n\
             while true do local w = gg.component(\"Wide\") end"
                .to_owned(),
        ),
        (
            "HANDLED: gg.component of 256 fields",
            "local t = {} for i = 1, 256 do t[\"f\" .. i] = 0 end\n\
             local Wide = gg.declare(\"Wide\", t)\n\
             while true do local w = gg.component(\"Wide\") end"
                .to_owned(),
        ),
        (
            "TEXT: gg.component's list of types",
            "local Long = gg.declare(string.rep(\"T\", 65536), {})\n\
             while true do pcall(gg.component, \"Nope\") end"
                .to_owned(),
        ),
        (
            "CAUGHT: an error caught",
            "while true do pcall(error, \"x\") end".to_owned(),
        ),
        (
            "CODE: calls of 4,000 assignments",
            format!("local function f()\n{assignments}\nend\nwhile true do f() end"),
        ),
        (
            "CODE: a loop of 4,000 assignments",
            format!("while true do\n{assignments}\nend"),
        ),
        (
            "CODE: a loop of 4,000 powers",
            format!("while true do\n{powers}\nend"),
        ),
        (
            "POW: x ^ y",
            "local x, y = tonumber(\"1.5\"), tonumber(\"1.0001\")\n\
             while true do x = x ^ y end"
                .to_owned(),
        ),
        (
            "POW: math.pow(x, y)",
            "local x, y = tonumber(\"1.5\"), tonumber(\"1.0001\")\n\
             while true do x = math.pow(x, y) end"
                .to_owned(),
        ),
        (
            "REINSERTED: rehash of 4,095 keys",
            "local t = {}\nfor i = 1, 4095 do t[\"k\" .. i] = true end\n\
             local k = 1\nwhile true do t[-k] = nil k += 1 end"
                .to_owned(),
        ),
        (
            "REINSERTED: rehash of 65,535 keys",
            "local t = {}\nfor i = 1, 65535 do t[\"k\" .. i] = true end\n\
             local k = 1\nwhile true do t[-k] = nil k += 1 end"
                .to_owned(),
        ),
        (
            "TMOVE: grow array with 4,095 hash",
            "local src, dst = { 1 }, {}\nfor i = 1, 4095 do dst[\"k\" .. i] = true end\n\
             local k = 1\nwhile true do table.move(src, 1, 1, k, dst) k += 1 end"
                .to_owned(),
        ),
        (
            "TMOVE: grow array 65,536",
            "local src = { 1 }\n\
             while true do local d = table.create(65536, 1) table.move(src, 1, 1, 65537, d) end"
                .to_owned(),
        ),
        (
            "SLOT: next over an empty table",
            "local t = table.create(65536) while true do local k = next(t) end".to_owned(),
        ),
        (
            "SLOT: pairs' loop over an empty table",
            "local t = table.create(65536) while true do for k in pairs(t) do end end".to_owned(),
        ),
        (
            "SCANNED: table.maxn",
            "local t = table.create(65536) while true do local n = table.maxn(t) end".to_owned(),
        ),
        (
            "CLEARED: table.clear",
            "local t = table.create(65536) while true do table.clear(t) end".to_owned(),
        ),
        (
            "CLONED: table.clone",
            "local t = table.create(4096) while true do local c = table.clone(t) end".to_owned(),
        ),
        (
            "FOREACH: table.foreach's calls",
            "local t, none = table.create(4096, true), function() end\n\
             while true do table.foreach(t, none) end"
                .to_owned(),
        ),
        (
            "UNWOUND: an error caught 100 calls deep",
            "local t = setmetatable({}, { __index = function() error(\"x\") end })\n\
             for _ = 1, 99 do\n\
             local inner = t\n\
             t = setmetatable({}, { __index = function(_, k) return inner[k] end })\n\
             end\n\
             local function read() return t.x end\n\
             while true do pcall(read) end"
                .to_owned(),
        ),
        (
            "REHASHED: a table of 65,536 slots",
            "local t = table.create(65536, true)\nt.a, t.b, t.c = 1, 2, 3\nlocal k = 1000000\n\
             while true do t[k] = true t[k] = nil k += 1 end"
                .to_owned(),
        ),
        (
            "CHAINED: `__index` through 99 tables",
            "local t = {}\nfor _ = 1, 99 do t = setmetatable({}, { __index = t }) end\n\
             while true do local v = t.missing end"
                .to_owned(),
        ),
        (
            "CHAINED: `__newindex` through 99",
            "local t = {}\nfor _ = 1, 99 do t = setmetatable({}, { __newindex = t }) end\n\
             while true do t.x = 1 end"
                .to_owned(),
        ),
        (
            "NUMERALS: utf8.codes' place",
            "local f, s = utf8.codes(\"\"), \"0.\" .. string.rep(\"1\", 65534)\n\
             while true do f(\"\", s) end"
                .to_owned(),
        ),
        (
            "NUMERALS: string.rep's count refused",
            "local s = string.rep(\"1\", 65536) while true do pcall(string.rep, \"x\", s) end"
                .to_owned(),
        ),
        (
            "CAUGHT: an engine error caught",
            "while true do pcall(gg.hex, \"#\") end".to_owned(),
        ),
        (
            "COMPARED: `<` of 1 MiB strings",
            "local a = string.rep(\"x\", 1048576) .. \"a\"\n\
             local b = string.rep(\"x\", 1048576) .. \"b\"\n\
             while true do local c = a < b end"
                .to_owned(),
        ),
        (
            "CONVERTED: tonumber",
            "local s = string.rep(\"1\", 65536) while true do local n = tonumber(s) end".to_owned(),
        ),
        (
            "CONVERTED: arithmetic",
            "local s = string.rep(\"1\", 65536) while true do local n = s + 0 end".to_owned(),
        ),
        (
            "JOINED: `..`",
            "local s = string.rep(\"x\", 65536) while true do local c = s .. s end".to_owned(),
        ),
        (
            "VALUES: g(...)",
            "local t = table.create(100000, 1)\nlocal function g(...) end\n\
             local function f(...) while true do g(...) end end\nf(unpack(t))"
                .to_owned(),
        ),
        (
            "VALUES: math.max(...)",
            "local t = table.create(100000, 1)\n\
             local function f(...) while true do local m = math.max(...) end end\nf(unpack(t))"
                .to_owned(),
        ),
        (
            "VALUES: {...}",
            "local t = table.create(100000, 1)\n\
             local function f(...) while true do local c = {...} end end\nf(unpack(t))"
                .to_owned(),
        ),
        (
            "DIGIT: %f of 1e300",
            "local t, f = table.create(20, 1e300), string.rep(\"%f\", 20)\n\
             while true do local s = string.format(f, unpack(t)) end"
                .to_owned(),
        ),
        (
            "TEXT: gg.hex",
            "local s = string.rep(\"#\", 1048576) while true do pcall(gg.hex, s) end".to_owned(),
        ),
        (
            "TEXT: gg.component",
            "local s = string.rep(\"C\", 1048576) while true do pcall(gg.component, s) end"
                .to_owned(),
        ),
        (
            "TEXT: gg.data",
            "local s = string.rep(\"k\", 1048576) while true do local d = gg.data(s, s) end"
                .to_owned(),
        ),
        (
            "TEXT: a table of handles' names",
            "local Long = gg.declare(\"Long\", { [string.rep(\"f\", 65536)] = 0 })\n\
             while true do pcall(function() return Long.missing end) end"
                .to_owned(),
        ),
        (
            "SHOWN: print",
            "local t = table.create(4096, 1.5) while true do print(unpack(t)) end".to_owned(),
        ),
    ];
    let ticks = [
        (
            "TEXT: a field's write",
            "local s = string.rep(\"w\", 1048576)\n\
             while true do entity[Measured.text] = s end"
                .to_owned(),
        ),
        (
            "MADE: a field's read",
            "entity[Measured.text] = string.rep(\"r\", 65536)\n\
             while true do local n = #entity[Measured.text] end"
                .to_owned(),
        ),
        (
            "ENTRY: gg.send's fields",
            "local t = {} for i = 1, 256 do t[\"k\" .. i] = i end\n\
             while true do gg.send(entity, \"e\", t) end"
                .to_owned(),
        ),
        (
            "ENTRY: gg.spawn's fields",
            "local t = {} for i = 1, 256 do t[\"k\" .. i] = i end\n\
             while true do pcall(gg.spawn, { Big = t }) end"
                .to_owned(),
        ),
        (
            "ROOM: gg.send of an empty table",
            "local t = table.create(65536)\nwhile true do gg.send(entity, \"e\", t) end".to_owned(),
        ),
        (
            "ROOM: gg.save of an empty table",
            "local t = table.create(65536)\nwhile true do gg.save(\"k\", t) end".to_owned(),
        ),
        (
            "TILE: gg.fits on a tile world",
            "local at = vector.create(0.5, -0.5, 0)\n\
             while true do local fits = gg.fits(at, 64, 64) end"
                .to_owned(),
        ),
    ];
    // A call into a script that loops a call in a world made for it ([`worldly_cases`]).
    let worldly = |setup: &Made, body: &str| {
        let mut least = f64::MAX;
        for _ in 0..3 {
            let mut world = World::default();
            let entity = setup(&mut world);
            let mut host = Host::new(None).expect("Luau starts");
            let start = Instant::now();
            let ran = called::<()>(&mut host, &mut world, body, of(entity));
            let took = start.elapsed().as_secs_f64();
            assert!(over(&ran), "{body}: {ran:?}");
            least = least.min(took);
        }
        least
    };
    let worlds = worldly_cases();
    // The first runs warm the machine up, which would make the loop's budget look long.
    budget(&cases[0].1);
    let looped = budget(&cases[0].1);
    let show = |name: &str, took: f64| {
        let times = took / looped;
        eprintln!(
            "{name:36} {:8.3} ms  {times:5.2} times a loop's",
            took * 1e3
        );
    };
    for (name, body) in &cases {
        show(name, budget(body));
    }
    for (name, body) in &ticks {
        show(name, ticked(body));
    }
    for (name, setup, body) in &worlds {
        show(name, worldly(setup, body));
    }
    // Direct measures of TileGen/TerrainGen fills and rerun VM start + bytecode loads against the
    // loop's budget so their rates stay calibrated in release.
    {
        use crate::{TerrainGen, TileGen};
        let gen_side = TileGen {
            width: 128,
            height: 128,
            ..TileGen::default()
        };
        let cost_side = hooks::tile_gen_fill(gen_side.fill_tiles());
        let runs_side = (u64::from(BUDGET) / cost_side.max(1)).max(1);
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_side {
                std::hint::black_box(gen_side.generate());
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("FILL: TileGen 128x128", least);

        let gen_terrain = TerrainGen {
            width: 32,
            height: 32,
            sites: Vec::new(),
            ..TerrainGen::default()
        };
        let cost_terrain = hooks::terrain_gen_fill(gen_terrain.fill_tiles());
        let runs_terrain = (u64::from(BUDGET) / cost_terrain.max(1)).max(1);
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_terrain {
                std::hint::black_box(gen_terrain.generate());
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("FILL: TerrainGen 32x32 (no sites)", least);

        let gen_terrain_sites = TerrainGen {
            width: 32,
            height: 32,
            ..TerrainGen::default()
        };
        let cost_terrain_sites = hooks::terrain_gen_fill(gen_terrain_sites.fill_tiles());
        let runs_terrain_sites = (u64::from(BUDGET) / cost_terrain_sites.max(1)).max(1);
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_terrain_sites {
                std::hint::black_box(gen_terrain_sites.generate());
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("FILL: TerrainGen 32x32 (sites)", least);

        let runs_vm = (u64::from(BUDGET) / super::mods::RERUN_VM_START.max(1)).max(1);
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_vm {
                let held = Held::new("cal".to_owned(), crate::grant::Grant::default());
                std::hint::black_box(Host::new(Some((held, 64 << 20))).expect("vm"));
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("RERUN: VM start", least);

        let big = format!("local _ = \"{}\"", "x".repeat(512 << 10));
        let compiled = super::compile::compiled("cal.luau", &big).expect("compiles");
        let bc_cost = super::mods::rerun_bytecode(compiled.bytecode.len());
        let runs_bc = (u64::from(BUDGET) / bc_cost.max(1)).max(1);
        let host = Host::new(None).expect("vm");
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_bc {
                let f = host
                    .lua
                    .load(&compiled.bytecode[..])
                    .set_mode(mlua::chunk::ChunkMode::Binary)
                    .into_function()
                    .expect("loads");
                std::hint::black_box(f);
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("RERUN: 512 KiB string bytecode", least);

        let mut code_src = String::from("local t = {}\n");
        for i in 0..4000 {
            code_src.push_str(&format!("t.f{i} = function(a) return a + {i} end\n"));
        }
        let code_compiled = super::compile::compiled("cal_code.luau", &code_src).expect("compiles");
        let code_cost = super::mods::rerun_bytecode(code_compiled.bytecode.len());
        let runs_code = (u64::from(BUDGET) / code_cost.max(1)).max(1);
        let mut least = f64::MAX;
        for _ in 0..3 {
            let start = Instant::now();
            for _ in 0..runs_code {
                let f = host
                    .lua
                    .load(&code_compiled.bytecode[..])
                    .set_mode(mlua::chunk::ChunkMode::Binary)
                    .into_function()
                    .expect("loads");
                std::hint::black_box(f);
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("RERUN: code-heavy bytecode load", least);

        // Dense WFC site: 16x16 grid of varied symbols -> ~1,568 unique patterns -> tests worst-case
        // Model::learn time against `terrain_maker` cost.
        let mut dense_example = Vec::with_capacity(16);
        let syms: Vec<char> = ('a'..='p').collect();
        for y in 0..16usize {
            let mut row = String::with_capacity(16);
            for x in 0..16usize {
                if x == 0 || y == 0 || x == 15 || y == 15 {
                    row.push('?');
                } else {
                    let h = (x * 37 + y * 91 + x * y * 13) % syms.len();
                    row.push(syms[h]);
                }
            }
            dense_example.push(row);
        }
        let mut dense = TerrainGen {
            width: 1,
            height: 1,
            ..TerrainGen::default()
        };
        dense.sites[0].example = dense_example;
        let (entries, site_pairs) = dense.maker_work();
        let dense_cost = hooks::terrain_maker(entries, site_pairs);
        let runs_dense = (u64::from(BUDGET) / dense_cost.max(1)).max(1);
        let mut least = f64::MAX;
        for round in 0..3u64 {
            let start = Instant::now();
            for i in 0..runs_dense {
                let mut g = dense.clone();
                // Distinct example per iteration so MODELS cache misses and Model::learn runs.
                let tag = round * runs_dense + i;
                let a = char::from_u32('a' as u32 + (tag % 26) as u32).expect("ch");
                let b = char::from_u32('A' as u32 + ((tag / 26) % 26) as u32).expect("ch");
                g.sites[0].example[1].replace_range(1..3, &format!("{a}{b}"));
                g.seed = tag + 100;
                std::hint::black_box(g.generate());
            }
            least = least.min(start.elapsed().as_secs_f64());
        }
        show("MAKER: dense 16x16 WFC site", least);
    }
}

/// A world for a measure of a call whose work grows with the world, and the entity its loop is
/// given ([`charges_last_about_a_loop_s_budget`]).
type Made = fn(&mut World) -> Entity;

/// The cases of [`charges_last_about_a_loop_s_budget`] whose calls' work grows with the world:
/// each its name, its world, and a call's loop, given the world's entity.
fn worldly_cases() -> Vec<(&'static str, Made, &'static str)> {
    use crate::{
        Belt, BeltItem, BeltItems, BodyType, BoxCollider3D, Name, NavMeshVolume, Need, Needs,
        RigidBody3D, Sand, SandMaterial, SandMotion, Swarmer2D, Tile, TileMap, Transform, Tween,
        Tweens,
    };
    use gg_core::math::Vec4;

    fn wide(world: &mut World, fields: u32) {
        let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
        let wide = (0..fields).map(|f| number(format!("f{f}"))).collect();
        world.declare("Wide", "", wide).expect("declared");
    }
    fn crowd(world: &mut World) -> Entity {
        wide(world, 1);
        for i in 0..10_000 {
            let named = world.spawn(Name(format!("n{i}")));
            world.add_default(named, "Wide").expect("added");
        }
        world.spawn(())
    }
    fn maze(world: &mut World) -> Entity {
        let fixed = || RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        let slab = |x: f64, scale: Vec3| Transform {
            translation: DVec3::new(x, -0.5, 0.0),
            scale,
            ..Transform::IDENTITY
        };
        world.spawn((
            slab(0.0, Vec3::new(40.0, 1.0, 40.0)),
            fixed(),
            BoxCollider3D::default(),
        ));
        for x in 0..12 {
            for z in 0..12 {
                let (x, z) = (f64::from(x) * 3.0 - 16.5, f64::from(z) * 3.0 - 16.5);
                let pillar = Transform::from_xyz(x, 1.0, z);
                world.spawn((pillar, fixed(), BoxCollider3D::default()));
            }
        }
        world.spawn((
            slab(60.0, Vec3::new(4.0, 1.0, 4.0)),
            fixed(),
            BoxCollider3D::default(),
        ));
        let volume = NavMeshVolume {
            size: Vec3::new(90.0, 4.0, 44.0),
            ..NavMeshVolume::default()
        };
        world.spawn((Transform::from_xyz(20.0, 0.0, 0.0), volume));
        let (from, to) = (Vec3::new(-19.0, 0.0, -19.0), Vec3::new(60.0, 0.0, 0.0));
        assert_eq!(
            world.find_path(from, to),
            None,
            "baked, with no path to the island"
        );
        world.spawn(())
    }
    vec![
        (
            "DIGITS: math.sin of digits",
            |world| world.spawn(()),
            "local s = string.rep(\"1\", 65536) while true do pcall(math.sin, s) end",
        ),
        (
            "BELTED: a line's items",
            |world| {
                let items = BeltItems::from(vec![BeltItem { gap: 1, kind: 0 }; 100_000]);
                let belt = Belt {
                    length: 1 << 26,
                    spacing: 1,
                    items,
                    ..Belt::default()
                };
                world.spawn(belt)
            },
            "local e = ... while true do gg.belt_insert(e, 0, 1) gg.belt_take(e, 0, 0) end",
        ),
        (
            "VALUE: gg.load",
            |world| {
                let list = Value::List(vec![Value::F64(1.0); 10_000]);
                world.insert_resource(super::saves::Saves::of("big", list));
                world.spawn(())
            },
            "while true do local t = gg.load(\"big\") end",
        ),
        (
            "SOUGHT: an unknown type's error",
            |world| {
                let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
                for t in 0..50 {
                    let fields = (0..1000).map(|f| number(format!("f{f}"))).collect();
                    world
                        .declare(&format!("T{t}"), "", fields)
                        .expect("declared");
                }
                world.spawn(())
            },
            "local e = ... while true do pcall(gg.has, e, \"Nope\") end",
        ),
        (
            "VALUE: gg.add of 32 fields",
            |world| {
                wide(world, 32);
                world.spawn(())
            },
            "local e = ... while true do gg.add(e, \"Wide\") gg.remove(e, \"Wide\") end",
        ),
        (
            "FIELD: gg.tween among 1,000 tweens",
            |world| {
                wide(world, 1000);
                let e = world.spawn(());
                world.add_default(e, "Wide").expect("added");
                let tweens = (1..1000).map(|f| Tween::new("Wide", &format!("f{f}"), 0.0, 1.0, 1.0));
                world.insert(e, Tweens(tweens.collect())).expect("alive");
                e
            },
            "local e, W = ..., gg.component(\"Wide\") while true do gg.tween(e, W.f0, 1, 1) end",
        ),
        (
            "FIELD: gg.need among 10,000",
            |world| {
                let need = |n| Need {
                    name: format!("n{n}"),
                    ..Need::default()
                };
                let needs = Needs {
                    needs: (0..10_000).map(need).collect(),
                };
                world.spawn(needs)
            },
            "local e = ... while true do local n = gg.need(e, \"n\") end",
        ),
        (
            "RANKED: gg.find after a spawn",
            crowd,
            "while true do gg.spawn({}) local f = gg.find(\"n7\") end",
        ),
        (
            "LISTED: gg.find unchanged",
            crowd,
            "while true do local f = gg.find(\"n7\") end",
        ),
        (
            "RANKED: gg.each after a spawn",
            crowd,
            "while true do gg.spawn({ Wide = {} }) local l = gg.each(\"Wide\") end",
        ),
        (
            "LISTED: gg.each unchanged",
            crowd,
            "while true do local l = gg.each(\"Wide\") end",
        ),
        (
            "SEARCHED: gg.find_path",
            maze,
            "local from, to = vector.create(-19, 0, -19), vector.create(60, 0, 0)\n\
             while true do local p = gg.find_path(from, to) end",
        ),
        (
            "ROWS: gg.nearest_swarmer",
            |world| {
                for i in 0..20_000 {
                    let at = Transform::from_xyz(f64::from(i), 0.0, 0.0);
                    world.spawn((at, Swarmer2D::default()));
                }
                world.spawn(())
            },
            "local at = vector.create(-5, 0, 0) while true do gg.nearest_swarmer(at) end",
        ),
        (
            "STEPPED_OVER: gg.carve far along its rows",
            |world| {
                let map = TileMap {
                    tiles: vec!["#".repeat(4096); 64],
                    legend: vec![Tile::new('#', 0).solid()].into(),
                    ..TileMap::default()
                };
                world.spawn((Transform::IDENTITY, map))
            },
            "local at = vector.create(4000.5, -0.5, 0) while true do gg.carve(at, 0.2) end",
        ),
        (
            "TILE: gg.paint_sand",
            |world| {
                let materials = ["air", "sand", "water"]
                    .map(|name| SandMaterial::new(name, SandMotion::Powder, 1.0, Vec4::ONE));
                let mut grid = Sand::new(512, 512, materials.to_vec());
                grid.make();
                world.spawn((Transform::IDENTITY, grid))
            },
            "local at, n = vector.create(256, -256, 0), 0\n\
             while true do n = 1 - n gg.paint_sand(at, 16, n == 0 and \"sand\" or \"water\") end",
        ),
        (
            "PLACED: gg.carve among 1,000 empty maps",
            empty_maps,
            "local at = vector.create(1, -1, 0) while true do gg.carve(at, 1) end",
        ),
        (
            "PLACED: gg.tile among 1,000 empty maps",
            empty_maps,
            "local at = vector.create(1, -1, 0) while true do local t = gg.tile(at) end",
        ),
        (
            "PLACED: gg.paint_sand among 1,000 grids out of reach",
            |world| {
                let materials = ["air", "sand"]
                    .map(|name| SandMaterial::new(name, SandMotion::Powder, 1.0, Vec4::ONE));
                for _ in 0..1000 {
                    let mut grid = Sand::new(1, 1, materials.to_vec());
                    grid.make();
                    world.spawn((Transform::IDENTITY, grid));
                }
                world.spawn(())
            },
            "local at = vector.create(1e6, 1e6, 0) while true do gg.paint_sand(at, 1, \"sand\") end",
        ),
        (
            "LOOKED_UP: gg.carve of a tile past ASCII, a legend of 10,000",
            |world| {
                let tiles =
                    (0..10_000u32).map(|n| Tile::new(char::from_u32(0x4e00 + n).unwrap_or('#'), 0));
                let map = TileMap {
                    tiles: vec!["é".to_owned()],
                    legend: tiles.collect(),
                    ..TileMap::default()
                };
                world.spawn((Transform::IDENTITY, map))
            },
            "local at = vector.create(0.5, -0.5, 0) while true do gg.carve(at, 0.2) end",
        ),
        (
            "LOOKED_UP: gg.paint_sand of a grid of 256 materials",
            |world| {
                let materials = (0..256).map(|m| {
                    let name = format!("m{m}");
                    SandMaterial::new(&name, SandMotion::Powder, 1.0, Vec4::ONE)
                });
                let grid = Sand::new(512, 512, materials.collect());
                let grid = world.spawn((Transform::IDENTITY, grid));
                // A step, so a change wakes the cells round it.
                crate::sand::step(world);
                grid
            },
            "local at, n = vector.create(256, -256, 0), 0\n\
             while true do n = 1 - n gg.paint_sand(at, 16, n == 0 and \"m1\" or \"m2\") end",
        ),
        (
            "NAMES_COMPARED: gg.find, 100 1 KiB names",
            |world| {
                for i in 0..100 {
                    world.spawn(Name(format!("{}{i:03}", "n".repeat(1024))));
                }
                world.spawn(())
            },
            "while true do gg.spawn({ Name = \"z\" }) local f = gg.find(\"q\") end",
        ),
        (
            "HIT: gg.strike sending 500 SwarmHits",
            |world| {
                for i in 0..500 {
                    let at = Transform::from_xyz(f64::from(i), 0.0, 0.0);
                    let swarmer = Swarmer2D {
                        events: true,
                        ..Swarmer2D::default()
                    };
                    world.spawn((at, swarmer));
                }
                world.spawn(())
            },
            "while true do gg.strike(vector.zero, 1e6, 0) end",
        ),
        (
            "CHILD: gg.fits on a map of 1,000 children",
            |world| {
                let map = TileMap {
                    tiles: vec![" ".repeat(4); 4],
                    ..TileMap::default()
                };
                let map = world.spawn((Transform::IDENTITY, map));
                for i in 0..1000 {
                    let at = Transform::from_xyz(-10.0 - f64::from(i), 0.0, 0.0);
                    let footprint = crate::Footprint {
                        columns: 1,
                        rows: 1,
                        solid: true,
                    };
                    let child = world.spawn((at, footprint));
                    world.set_parent(child, Some(map)).expect("alive");
                }
                world.spawn(())
            },
            "local at = vector.create(1.5, -1.5, 0) while true do local f = gg.fits(at, 1, 1) end",
        ),
        (
            "STEPPED_OVER: gg.tile far along é",
            |world| {
                let map = TileMap {
                    tiles: vec!["é".repeat(100_000)],
                    ..TileMap::default()
                };
                world.spawn((Transform::IDENTITY, map))
            },
            "local at = vector.create(99999.5, -0.5, 0) while true do local t = gg.tile(at) end",
        ),
        (
            "ROWS_COUNTED: gg.set_tile past a row's end",
            |world| {
                let mut tiles = vec![String::new()];
                tiles.extend((0..200).map(|_| "é".repeat(1000)));
                let map = TileMap {
                    tiles,
                    ..TileMap::default()
                };
                world.spawn((Transform::IDENTITY, map))
            },
            "local at = vector.create(5000.5, -0.5, 0) while true do gg.set_tile(at, \"#\") end",
        ),
        (
            "MAKER: TerrainGen no sites (seed)",
            |world| {
                let terrain = crate::TerrainGen {
                    sites: Vec::new(),
                    ..crate::TerrainGen::default()
                };
                world.spawn((Transform::IDENTITY, crate::TileWorld::default(), terrain))
            },
            "local e, T = ..., gg.component(\"TerrainGen\")\n\
             local at, s = vector.create(0.5, -0.5, 0), 1\n\
             while true do e[T.seed] = s s += 1 local t = gg.tile(at) end",
        ),
        (
            "MAKER: TerrainGen 17 distinct sites",
            |world| {
                // 17 distinct site examples exceed MODELS (16) and MOST_KEPT_MAKERS (8), so
                // every carve genuinely re-runs Model::learn for each world.
                for i in 0..17u32 {
                    let mut terrain = crate::TerrainGen {
                        seed: u64::from(i) + 1,
                        ..crate::TerrainGen::default()
                    };
                    let ch = char::from_u32('a' as u32 + i).expect("letter");
                    terrain.sites[0].example[2].replace_range(1..2, &ch.to_string());
                    world.spawn((Transform::IDENTITY, crate::TileWorld::default(), terrain));
                }
                world.spawn(())
            },
            "local at = vector.create(0.5, -0.5, 0) while true do gg.carve(at, 0.2) end",
        ),
        (
            "MAKER: TerrainGen default site (seed)",
            |world| {
                let terrain = crate::TerrainGen::default();
                world.spawn((Transform::IDENTITY, crate::TileWorld::default(), terrain))
            },
            "local e, T = ..., gg.component(\"TerrainGen\")\n\
             local at, s = vector.create(0.5, -0.5, 0), 1\n\
             while true do e[T.seed] = s s += 1 local t = gg.tile(at) end",
        ),
    ]
}

/// 1,000 empty maps, for the measures of calls that look among them.
fn empty_maps(world: &mut World) -> Entity {
    for _ in 0..1000 {
        let map = crate::TileMap::default();
        world.spawn((crate::Transform::IDENTITY, map));
    }
    world.spawn(())
}

/// Whether `ran` failed past its call's budget.
fn over<R: std::fmt::Debug>(ran: &mlua::Result<R>) -> bool {
    (ran.as_ref()).is_err_and(|error| error.to_string().contains("ran past its budget"))
}

/// An entity's handle, as a script holds it.
fn of(entity: Entity) -> mlua::LightUserData {
    handle(entity.to_bits())
}

/// A table of handles finds each handle by its field's name, and its type by its name, so a table
/// of a type's 25 fields looks up 26 among a VM's 5,000 handles. A table of a type of a 1 KiB name,
/// among 200 named alike but for their last bytes, looks up 2.
///
/// Where it scanned the VM's handles, it looked at thousands for each field: a budget of
/// `gg.component` of a type of 5,000 fields lasted 25 loops'. Where it found its type's name by a
/// scan of the handles, it compared each type's long name.
#[test]
fn a_table_of_handles_finds_each_handle_by_name() {
    use super::fields::LOOKED;

    let mut world = World::default();
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    for t in 0..200 {
        let fields = (0..25).map(|f| number(format!("f{f}"))).collect();
        world
            .declare(&format!("T{t}"), "", fields)
            .expect("declared");
    }
    let long = |t: u32| format!("{}{t:03}", "L".repeat(1024));
    for t in 0..200 {
        let fields = vec![number("f".to_owned())];
        world.declare(&long(t), "", fields).expect("declared");
    }
    let mut host = Host::new(None).expect("Luau starts");
    host.lua
        .globals()
        .raw_set("long", long(7))
        .expect("a global");
    let reached = "for t = 0, 199 do local _ = gg.component(\"T\" .. t) end\n\
                   local L = string.rep(\"L\", 1024)\n\
                   for t = 0, 199 do local _ = gg.component(L .. string.format(\"%03d\", t)) end";
    called::<()>(&mut host, &mut world, reached, ()).expect("reached");
    LOOKED.set(0);
    let one = "local _ = gg.component(\"T1\")";
    called::<()>(&mut host, &mut world, one, ()).expect("reached");
    assert_eq!(LOOKED.get(), 26, "a type of 25 fields among 5,000 handles");
    LOOKED.set(0);
    let one = "local _ = gg.component(long)";
    called::<()>(&mut host, &mut world, one, ()).expect("reached");
    assert_eq!(LOOKED.get(), 2, "a type among 200 of long names alike");
}

/// `gg.belt_insert` and `gg.belt_take` pay for the items their line holds, which they walk and
/// shift: a loop of them on a line of a million items runs past its budget, and a take from a short
/// line goes on.
///
/// Where each cost one interrupt, the loop walked 400 million items.
#[test]
fn a_line_s_calls_pay_for_its_items() {
    use crate::{Belt, BeltItem, BeltItems};

    let mut world = World::default();
    let items = |count| BeltItems::from(vec![BeltItem { gap: 1, kind: 0 }; count]);
    let belt = Belt {
        length: 1 << 26,
        spacing: 1,
        items: items(1_000_000),
        ..Belt::default()
    };
    let line = world.spawn(belt);
    let mut host = Host::new(None).expect("Luau starts");
    let looped = "local line = ...\n\
                  for i = 1, 200 do gg.belt_insert(line, 0, 1) gg.belt_take(line, 0, 0) end";
    let ran = called::<()>(&mut host, &mut world, looped, of(line));
    assert!(over(&ran), "{ran:?}");
    world.get_mut::<Belt>(line).expect("a line").items = items(33);
    let once = "local line = ...\ngg.belt_take(line, 0, 0)";
    called::<()>(&mut host, &mut world, once, of(line)).expect("a take of a short line fits");
}

/// A number given as a string pays for its digits, and is converted once: a loop of calls given a
/// MiB of them runs past its budget, whichever call reads the number, `math.random` included, and
/// a numeric string still reads as its number. `gg.fits` pays 2 digits an interrupt, where it
/// paid 8 digits one.
///
/// Where mlua converted it unpaid, the loops ran their 200 calls, converting 200 MiB, and the 4
/// calls of `gg.fits` fit.
#[test]
fn a_number_given_as_digits_pays_for_them() {
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let digits = "local s = string.rep(\"1\", 1048576)\n";
    for (call, calls) in [
        ("pcall(gg.quat.from_rotation_x, s)", 200),
        ("pcall(math.sin, s)", 200),
        ("pcall(math.random, s)", 200),
        ("pcall(gg.nearest_swarmer, vector.create(0, 0, 0), s)", 200),
        ("pcall(gg.fits, vector.create(0, 0, 0), s, 1)", 4),
    ] {
        let looped = format!("{digits}for i = 1, {calls} do {call} end");
        let ran = called::<()>(&mut host, &mut world, &looped, ());
        assert!(over(&ran), "{call}: {ran:?}");
    }
    let read = "return math.atan2(\"0\", \"1\"), math.random(\"1\"), \
                gg.quat.from_rotation_x(\"0\")";
    let read: (f64, f64, mlua::Vector) = called(&mut host, &mut world, read, ()).expect("read");
    assert_eq!((read.0, read.1, read.2.w()), (0.0, 1.0, 1.0));
    let refused = called::<()>(&mut host, &mut world, "math.sin(\"one\")", ());
    let refused = refused.expect_err("not a number").to_string();
    assert!(refused.contains("string"), "{refused}");
}

/// The error for a type the world lacks pays first for its walk of every type's fields, which it
/// looks among for a field of that name, and for its list of the types: a loop of such errors
/// among 50,000 fields runs past its budget, whichever call makes it.
///
/// Where they paid for the name alone, each loop walked 20 million fields.
#[test]
fn an_unknown_type_s_error_pays_for_its_walk() {
    let mut world = World::default();
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    for t in 0..50 {
        let fields = (0..1000).map(|f| number(format!("f{f}"))).collect();
        world
            .declare(&format!("T{t}"), "", fields)
            .expect("declared");
    }
    let entity = world.spawn(());
    let mut host = Host::new(None).expect("Luau starts");
    for call in [
        "pcall(gg.has, e, \"Nope\")",
        "pcall(gg.each, \"Nope\")",
        "pcall(gg.add, e, \"Nope\")",
        "pcall(gg.remove, e, \"Nope\")",
        "pcall(gg.spawn, { Nope = {} })",
    ] {
        let looped = format!("local e = ...\nfor i = 1, 400 do {call} end");
        let ran = called::<()>(&mut host, &mut world, &looped, of(entity));
        assert!(over(&ran), "{call}: {ran:?}");
    }
    let once = called::<()>(&mut host, &mut world, "gg.has(..., \"Nope\")", of(entity));
    assert_eq!(code_of(&once), Some("reflect.unknown_type"));
}

/// `gg.load` pays first for what it makes, as `gg.data` does: a loop of loads of a save of 900,000
/// values runs past its budget before it makes the first, and a load of a thousand fits.
///
/// Where it paid for the save's name alone, the loop made 2.7 million values.
#[test]
fn a_load_pays_for_its_save() {
    use super::saves::Saves;

    let mut world = World::default();
    let list = |count| Value::List(vec![Value::F64(1.0); count]);
    world.insert_resource(Saves::of("big", list(900_000)));
    let mut host = Host::new(None).expect("Luau starts");
    let looped = "for i = 1, 3 do local t = gg.load(\"big\") end";
    let ran = called::<()>(&mut host, &mut world, looped, ());
    assert!(over(&ran), "{ran:?}");
    world.insert_resource(Saves::of("small", list(1000)));
    let read = "return #gg.load(\"small\")";
    let read: usize = called(&mut host, &mut world, read, ()).expect("a small save fits");
    assert_eq!(read, 1000);
}

/// `gg.find` and `gg.each` pay as if their index were made afresh at each pass: for a sort of
/// what they read after the relevant component changed. A loop that spawns a named entity and
/// calls `gg.find`, or spawns a `Crowd` and calls `gg.each`, among 10,000 entities runs past its
/// budget, while spawning unnamed `Crowd` entities leaves `gg.find` cheap.
#[test]
fn finding_after_a_change_pays_for_a_sort() {
    use crate::Name;

    #[derive(Clone, Component)]
    struct Crowd;

    let mut world = World::default();
    world.register::<Crowd>().expect("described");
    for i in 0..10_000 {
        world.spawn((Crowd, Name(format!("n{i}"))));
    }
    let mut host = Host::new(None).expect("Luau starts");
    for (spawn, call) in [
        ("{ Name = \"x\" }", "local e = gg.find(\"n7\")"),
        ("{ Crowd = {} }", "local l = gg.each(\"Crowd\")"),
    ] {
        let looped = format!("for i = 1, 100 do gg.spawn({spawn}) {call} end");
        let ran = called::<()>(&mut host, &mut world, &looped, ());
        assert!(over(&ran), "{call}: {ran:?}");
    }
    let unnamed_finds = "for i = 1, 100 do gg.spawn({ Crowd = {} }) local e = gg.find(\"n7\") end";
    called::<()>(&mut host, &mut world, unnamed_finds, ())
        .expect("unnamed spawns do not invalidate gg.find");
    let finds = "for i = 1, 2000 do local e = gg.find(\"n7\") end";
    called::<()>(&mut host, &mut world, finds, ()).expect("unchanged finds fit");
    let lists = "for i = 1, 2 do local l = gg.each(\"Crowd\") end";
    called::<()>(&mut host, &mut world, lists, ()).expect("unchanged lists fit");
}

/// `gg.find`'s sort pays for the bytes of the names it compares, which a comparison of two names
/// alike at their start costs: a loop that spawns a named entity and then finds, among 200
/// entities named by 16 KiB alike but for their last bytes, runs past its budget at its first find.
/// Among short names, the same loop fits.
///
/// Where the sort paid for its comparisons alone, each find compared some 25 MB of names, and
/// the loop's 50 finds 1.3 GB.
#[test]
fn a_find_pays_for_the_bytes_its_sort_compares() {
    use crate::Name;

    let named = |long: bool| {
        let mut world = World::default();
        for i in 0..200 {
            let name = match long {
                true => format!("{}{i:03}", "n".repeat(16 << 10)),
                false => format!("n{i}"),
            };
            world.spawn(Name(name));
        }
        world
    };
    let looped = "for i = 1, 50 do gg.spawn({ Name = \"z\" }) local e = gg.find(\"q\") end";
    let mut host = Host::new(None).expect("Luau starts");
    let ran = called::<()>(&mut host, &mut named(true), looped, ());
    assert!(over(&ran), "long names: {ran:?}");
    let mut host = Host::new(None).expect("Luau starts");
    called::<()>(&mut host, &mut named(false), looped, ()).expect("short names fit");
}

/// Whether a loop of `call`, `times` times in one call into a script, runs past its budget:
/// `at` is (1, -1), `e` the entity given, and `host` holds what globals the call names.
fn loops_past(host: &mut Host, world: &mut World, call: &str, times: u32, entity: Entity) -> bool {
    let looped =
        format!("local at, e = vector.create(1, -1, 0), ...\nfor i = 1, {times} do {call} end");
    let ran = called::<()>(host, world, &looped, of(entity));
    let past = over(&ran);
    assert!(past || ran.is_ok(), "{call}: {ran:?}");
    past
}

/// A world of 20,000 swarmers in a row, for the calls that walk them.
fn swarm() -> World {
    let mut world = World::default();
    for i in 0..20_000 {
        let at = crate::Transform::from_xyz(f64::from(i), 0.0, 0.0);
        world.spawn((at, crate::Swarmer2D::default()));
    }
    world
}

/// `gg.nearest_swarmer` pays first for its walk of every swarmer: a loop of it among 20,000 runs
/// past its budget. Where it cost one interrupt, the loop walked 4 million.
#[test]
fn a_search_for_the_nearest_swarmer_pays_for_the_swarmers() {
    let mut world = swarm();
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    let call = "gg.nearest_swarmer(at)";
    assert!(loops_past(&mut host, &mut world, call, 200, e));
}

/// `gg.strike` pays first for its three walks of every swarmer: a loop of it among 20,000 runs
/// past its budget. Where it cost one interrupt, the loop walked 12 million.
#[test]
fn a_strike_pays_for_the_swarmers() {
    let mut world = swarm();
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    assert!(loops_past(
        &mut host,
        &mut world,
        "gg.strike(at, 1, 0)",
        200,
        e
    ));
}

/// A strike pays for each `SwarmHit` it sends what sending one costs: one that hits 5,000
/// swarmers with events fits its call's budget, and sends each its hit.
///
/// Where each hit paid as six of Luau's values, 192 interrupts, such a strike took nearly all of
/// its budget, and a game striking 5,000 swarmers failed.
#[test]
fn a_strike_of_thousands_fits() {
    use crate::{Swarmer2D, Transform};

    let mut world = World::default();
    for i in 0..5_000 {
        let at = Transform::from_xyz(f64::from(i % 100), f64::from(i / 100), 0.0);
        let swarmer = Swarmer2D {
            events: true,
            ..Swarmer2D::default()
        };
        world.spawn((at, swarmer));
    }
    let mut host = Host::new(None).expect("Luau starts");
    let struck = "local struck = 0\n\
                  for i = 1, 2 do struck = struck + gg.strike(vector.zero, 1e6, 0) end\n\
                  return struck";
    let struck: u32 = called(&mut host, &mut world, struck, ()).expect("fits");
    assert_eq!(struck, 10_000);
    world.turn_events();
    let hit = world.component_named("Swarmer2D").expect("registered");
    let sent = (0..world.received_events())
        .filter_map(|at| world.received_event(at))
        .filter(|&(entity, name, _)| name == "SwarmHit" && world.has(entity, hit))
        .count();
    assert_eq!(sent, 10_000);
}

/// `gg.carve` pays first for the bytes it steps over and moves along the rows in reach: a loop of
/// it over a map of 512 rows of 512 solid tiles runs past its budget. Where it paid for its symbol
/// alone, the loop stepped over and carved 50 million tiles.
#[test]
fn a_carve_pays_for_the_tiles_in_reach() {
    use crate::{Tile, TileMap, Transform};

    let mut world = World::default();
    let map = TileMap {
        tiles: vec!["#".repeat(512); 512],
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    world.spawn((Transform::IDENTITY, map));
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    assert!(loops_past(
        &mut host,
        &mut world,
        "gg.carve(at, 1e9)",
        200,
        e
    ));
}

/// Whether a loop of `gg.carve(at, 1e9)`, `times` times, runs past its budget in a world of `map`
/// and the maps `more` adds.
fn carves_past(map: crate::TileMap, more: usize, times: u32) -> bool {
    let mut world = World::default();
    world.spawn((crate::Transform::IDENTITY, map));
    for _ in 0..more {
        let map = crate::TileMap::default();
        world.spawn((crate::Transform::IDENTITY, map));
    }
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    loops_past(&mut host, &mut world, "gg.carve(at, 1e9)", times, e)
}

/// `gg.carve` pays first for each map it places, though it reaches none: a loop of it far from
/// 20,000 maps runs past its budget, and one far from a single map fits. Where it paid only for
/// what it reached of the maps, the loop placed 12 million maps.
#[test]
fn a_carve_pays_for_each_map_it_looks_at() {
    let far = |maps: usize| {
        let mut world = World::default();
        for _ in 0..maps {
            let map = crate::TileMap {
                tiles: vec!["#".to_owned()],
                ..crate::TileMap::default()
            };
            world.spawn((crate::Transform::IDENTITY, map));
        }
        let mut host = Host::new(None).expect("Luau starts");
        let e = world.spawn(());
        let call = "gg.carve(vector.create(-1e6, 1e6, 0), 1)";
        loops_past(&mut host, &mut world, call, 200, e)
    };
    assert!(far(20_000), "20,000 maps");
    assert!(!far(1), "one map");
}

/// `gg.carve` pays first for each row in reach, before it steps along them: a loop of it over a
/// map of 2 million empty rows runs past its budget. Where it paid only for the rows' bytes, the
/// loop stepped over 400 million rows.
#[test]
fn a_carve_pays_for_each_row_in_reach() {
    let map = crate::TileMap {
        tiles: vec![String::new(); 2_000_000],
        ..crate::TileMap::default()
    };
    assert!(carves_past(map, 0, 200));
}

/// `gg.carve` pays first for each map's legend, which its lookup reads: a loop of it over a map of
/// an empty row whose legend holds 70,000 tiles, too many for the lookup's table, runs past its
/// budget. Where it didn't, the loop read 360 million of the legend's tiles.
#[test]
fn a_carve_pays_for_each_legend_it_reads() {
    use crate::{Tile, TileMap};

    let tiles = (0..70_000u32).map(|n| Tile::new(char::from_u32(0x4e00 + n).unwrap_or('#'), 0));
    let map = TileMap {
        tiles: vec![String::new(); 2],
        legend: tiles.collect(),
        ..TileMap::default()
    };
    assert!(carves_past(map, 0, 20));
}

/// Two materials, air and sand, for grids.
fn sand_materials() -> Vec<crate::SandMaterial> {
    use crate::{SandMaterial, SandMotion};

    let materials = ["air", "sand"]
        .map(|name| SandMaterial::new(name, SandMotion::Powder, 1.0, gg_core::math::Vec4::ONE));
    materials.to_vec()
}

/// `gg.paint_sand` pays first for the cells in reach: a loop of it over most of a grid of 512 by
/// 512 runs past its budget. Where it paid for its names alone, the loop looked at 50 million
/// cells.
#[test]
fn a_paint_pays_for_the_cells_in_reach() {
    use crate::{Sand, Transform};

    let mut world = World::default();
    let mut grid = Sand::new(512, 512, sand_materials());
    grid.make();
    world.spawn((Transform::IDENTITY, grid));
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    let call = "gg.paint_sand(at, 1e4, \"sand\")";
    assert!(loops_past(&mut host, &mut world, call, 200, e));
}

/// Whether a loop of `gg.paint_sand` far from every grid, 200 times, runs past its budget among
/// `count` grids of a cell of `materials`, made of `shapes`.
fn paints_past(
    count: usize,
    materials: &[crate::SandMaterial],
    shapes: &[crate::SandShape],
) -> bool {
    use crate::{Sand, Transform};

    let mut world = World::default();
    for _ in 0..count {
        let mut grid = Sand::new(1, 1, materials.to_vec());
        grid.shapes = shapes.to_vec();
        grid.make();
        world.spawn((Transform::IDENTITY, grid));
    }
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    let paint = "gg.paint_sand(vector.create(1e6, 1e6, 0), 1, \"sand\")";
    loops_past(&mut host, &mut world, paint, 200, e)
}

/// `gg.paint_sand` pays first for each grid it places, though none is in reach nor holds its
/// material: a loop of it among 20,000 grids of a cell and no materials, far from them all, runs
/// past its budget, and one among a few fits. Where it paid only for the names it looked up and
/// the cells in reach, the loop placed 4 million grids.
#[test]
fn a_paint_pays_for_each_grid_it_looks_at() {
    assert!(paints_past(20_000, &[], &[]), "20,000 grids");
    assert!(!paints_past(3, &[], &[]), "a few grids");
}

/// `gg.paint_sand` pays first for the shapes it digests, to tell whether each grid it paints is
/// made: a loop of it over a grid made of a polygon of 200,000 points runs past its budget. Where
/// it didn't, the loop digested 640 MB of points.
#[test]
fn a_paint_pays_for_the_shapes_it_digests() {
    use gg_core::math::Vec2;

    use crate::{SandForm, SandShape};

    let points = (0..200_000).map(|i| Vec2::new(i as f32, (i % 2) as f32));
    let shape = SandShape {
        material: "sand".to_owned(),
        form: SandForm::Polygon {
            points: points.collect(),
        },
        ..SandShape::default()
    };
    assert!(paints_past(1, &sand_materials(), &[shape]));
}

/// Each loop fits among a few maps or grids and spends its budget among 20,000.
/// Each call gets a fresh budget. Run writes last so they can't change what the reads see.
fn check_search_cost<C: crate::ecs::Writable>(make: impl Fn() -> C, calls: &[&str]) {
    for count in [3, 20_000] {
        let mut world = World::default();
        for _ in 0..count {
            world.spawn((crate::Transform::IDENTITY, make()));
        }
        let mut host = Host::new(None).expect("Luau starts");
        let e = world.spawn(());
        for call in calls {
            let past = loops_past(&mut host, &mut world, call, 200, e);
            assert_eq!(past, count == 20_000, "{call} among {count}");
        }
    }
}

#[test]
fn tile_calls_pay_for_each_map() {
    check_search_cost(
        crate::TileMap::default,
        &["gg.tile(at)", "gg.fits(at, 1, 1)", "gg.set_tile(at, \"#\")"],
    );
}

#[test]
fn floor_calls_pay_for_each_tile_world() {
    check_search_cost(
        crate::TileWorld::default,
        &["gg.floor(at)", "gg.set_floor(at, nil)"],
    );
}

#[test]
fn reading_sand_pays_for_each_grid() {
    let grid = || crate::Sand::new(1, 1, sand_materials());
    check_search_cost(grid, &["gg.sand(at)"]);
}

/// Whether a loop of `call`, `times` times, runs past its budget on a map of `tiles` at the
/// origin, whose legend is `legend`.
fn on_map_past(tiles: Vec<String>, legend: Vec<crate::Tile>, call: &str, times: u32) -> bool {
    let mut world = World::default();
    let map = crate::TileMap {
        tiles,
        legend: legend.into(),
        ..crate::TileMap::default()
    };
    world.spawn((crate::Transform::IDENTITY, map));
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    loops_past(&mut host, &mut world, call, times, e)
}

/// `gg.tile`, `gg.set_tile` and `gg.fits` pay first for the bytes of a map's row they step over
/// to their tile's column: a loop of each at the end of a row of 200,000 characters past ASCII
/// runs past its budget. At its start, each loop fits.
///
/// Where they paid for the maps they looked among alone, each loop stepped over 80 MB of the row.
#[test]
fn a_walk_along_a_row_pays_for_its_bytes() {
    let row = || vec!["é".repeat(200_000)];
    for call in [
        "local t = gg.tile(far)",
        "gg.set_tile(far, \"é\")",
        "local fits = gg.fits(far, 1, 1)",
    ] {
        let far = format!("local far = vector.create(199999.5, -0.5, 0)\n{call}");
        assert!(on_map_past(row(), Vec::new(), &far, 200), "{call}");
        let near = format!("local far = vector.create(0.5, -0.5, 0)\n{call}");
        assert!(
            !on_map_past(row(), Vec::new(), &near, 200),
            "{call} at the start"
        );
    }
}

/// `gg.set_tile` past a row's end pays first for every row and its bytes, which it reads for the
/// widest: a loop of it past the end of an empty row, on a map of 200 rows of 1,000 characters past
/// ASCII, runs past its budget. Where it paid for the maps alone, the loop read 80 MB of rows.
#[test]
fn setting_a_tile_past_a_row_s_end_pays_for_every_row() {
    let mut tiles = vec![String::new()];
    tiles.extend((0..200).map(|_| "é".repeat(1000)));
    let call = "gg.set_tile(vector.create(5000.5, -0.5, 0), \"#\")";
    assert!(on_map_past(tiles, Vec::new(), call, 200));
}

/// `gg.fits` pays first for each child of the map it fits a footprint on, which it reads for a
/// footprint that stands there: a loop of it on a map of 20,000 children runs past its budget, and
/// a fit on a map of a few goes on. Where it didn't, the loop read 4 million children.
#[test]
fn fitting_a_footprint_pays_for_the_map_s_children() {
    use crate::{Footprint, TileMap, Transform};

    let fits_past = |children: usize| {
        let mut world = World::default();
        let map = TileMap {
            tiles: vec![" ".repeat(4); 4],
            ..TileMap::default()
        };
        let map = world.spawn((Transform::IDENTITY, map));
        for i in 0..children {
            let at = Transform::from_xyz(-10.0 - i as f64, 0.0, 0.0);
            let footprint = Footprint {
                columns: 1,
                rows: 1,
                solid: true,
            };
            let child = world.spawn((at, footprint));
            world.set_parent(child, Some(map)).expect("alive");
        }
        let mut host = Host::new(None).expect("Luau starts");
        let e = world.spawn(());
        let call = "local fits = gg.fits(at, 1, 1)";
        loops_past(&mut host, &mut world, call, 200, e)
    };
    assert!(fits_past(20_000), "20,000 children");
    assert!(!fits_past(3), "a few children");
}

/// `gg.fits` pays first for the legend its lookup reads: a loop of it on a map whose legend holds
/// 70,000 tiles, too many for the lookup's table, runs past its budget at its first call. Where it
/// didn't, each call read 18 million of the legend's tiles.
#[test]
fn fitting_a_footprint_pays_for_the_legend() {
    use crate::Tile;

    let tiles = (0..70_000u32).map(|n| Tile::new(char::from_u32(0x4e00 + n).unwrap_or('#'), 0));
    let call = "local fits = gg.fits(vector.create(0.5, -0.5, 0), 1, 1)";
    assert!(on_map_past(vec![" ".to_owned()], tiles.collect(), call, 3));
}

/// A carve finds the tiles it carves once, so it reads each map's legend once for its lookup,
/// though a mod's carve with a character past ASCII counts the bytes it adds first. Where it found
/// them twice, it read each legend twice.
#[test]
fn a_carve_reads_each_legend_once() {
    use crate::grant::Grant;
    use crate::tile_map::LOOKUPS;
    use crate::{Tile, TileMap, Transform};

    let mut world = World::default();
    let map = TileMap {
        tiles: vec!["###".to_owned(); 3],
        legend: vec![Tile::new('#', 0).solid(), Tile::new('é', 0)].into(),
        ..TileMap::default()
    };
    world.spawn((Transform::IDENTITY, map));
    let held = Held::new(
        "digger".to_owned(),
        Grant::parse(["write"]).expect("a grant"),
    );
    let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
    LOOKUPS.set(0);
    let carve = "return gg.carve(vector.create(1.5, -1.5, 0), 1, \"é\")";
    let carved: u32 = called(&mut modded, &mut world, carve, ()).expect("carved");
    assert_eq!(carved, 5);
    assert_eq!(LOOKUPS.get(), 1);
}

/// `gg.fits` pays first for the whole legend at each tile of its footprint, more than a lookup of
/// a character past ASCII compares: a loop of a fit of 64 by 64 tiles of `é`, on a map or a tile
/// world whose legend holds 20,000 tiles, runs past its budget, and one whose legend holds 10
/// fits.
#[test]
fn fitting_a_footprint_pays_for_the_legend_at_each_tile() {
    use crate::{Tile, TileWorld, Transform};

    let legend = |tiles: u32| -> Vec<Tile> {
        let tiles = (0..tiles).map(|n| Tile::new(char::from_u32(0x4e00 + n).unwrap_or('#'), 0));
        tiles.collect()
    };
    let call = "local fits = gg.fits(vector.create(0.5, -63.5, 0), 64, 64)";
    let map = || vec!["é".repeat(64); 64];
    assert!(on_map_past(map(), legend(20_000), call, 3), "a map");
    assert!(
        !on_map_past(map(), legend(10), call, 3),
        "a map of a short legend"
    );
    let on_world_past = |tiles: u32| {
        let mut world = World::default();
        let mut placed = TileWorld {
            legend: legend(tiles).into(),
            ..TileWorld::default()
        };
        for at in 0..64 * 64 {
            placed.set(None::<&crate::TileGen>, [at % 64, at / 64], 'é');
        }
        world.spawn((Transform::IDENTITY, placed));
        let mut host = Host::new(None).expect("Luau starts");
        let e = world.spawn(());
        loops_past(&mut host, &mut world, call, 3, e)
    };
    assert!(on_world_past(20_000), "a tile world");
    assert!(!on_world_past(10), "a tile world of a short legend");
}

/// Whether a loop of `call`, 20 times, runs past its budget on a tile world at the origin made by
/// `generator`.
fn on_terrain_past(generator: crate::TerrainGen, call: &str) -> bool {
    let mut world = World::default();
    let tiles = crate::TileWorld::default();
    world.spawn((crate::Transform::IDENTITY, tiles, generator));
    let mut host = Host::new(None).expect("Luau starts");
    let e = world.spawn(());
    loops_past(&mut host, &mut world, call, 20, e)
}

/// `gg.tile`, `gg.set_tile`, `gg.fits` and `gg.carve` pay first for the digest of a tile world's
/// `TerrainGen`, which they read to find its maker: a loop of each on a tile world whose
/// generator holds a string of 1 MiB runs past its budget, and on one of the default generator's
/// fits. Where they didn't, each loop digested 20 MiB, and the fit's 640 MiB.
#[test]
fn a_call_on_a_tile_world_pays_for_its_generator_s_digest() {
    use crate::TerrainGen;

    let long = || TerrainGen {
        ramps_on: "x".repeat(1 << 20),
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    let short = || TerrainGen {
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    for call in [
        "local t = gg.tile(at)",
        "gg.set_tile(at, \"x\")",
        "local fits = gg.fits(at, 4, 4)",
        "gg.carve(at, 1)",
    ] {
        assert!(on_terrain_past(long(), call), "{call}");
        assert!(
            !on_terrain_past(short(), call),
            "{call} of the default generator"
        );
    }
}

/// `gg.fits` on a tile world finds its generator's maker once, not twice a tile of its footprint:
/// a fit of 4 by 4 tiles on flat ground finds it once. Where it found it for each tile's level and
/// character, it digested the generator 32 times.
#[test]
fn fitting_a_footprint_on_a_tile_world_finds_its_maker_once() {
    use crate::terrain::MAKERS;
    use crate::{TerrainGen, TileWorld, Transform};

    let mut world = World::default();
    let generator = TerrainGen {
        terraces: Vec::new(),
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    world.spawn((Transform::IDENTITY, TileWorld::default(), generator));
    let mut host = Host::new(None).expect("Luau starts");
    MAKERS.set(0);
    let fit = "return gg.fits(vector.create(0.5, -3.5, 0), 4, 4)";
    let fits: bool = called(&mut host, &mut world, fit, ()).expect("fitted");
    assert!(fits, "every tile is flat and open");
    assert_eq!(MAKERS.get(), 1);
}

/// `gg.tween` pays first for the entity's tweens, which it compares the field's names with: a loop
/// of it on an entity of 4,000 tweens of a type of a 4 KiB name runs past its budget. Where it paid
/// for its options alone, the loop compared 3 GB of names.
#[test]
fn a_tween_pays_for_the_entity_s_tweens() {
    use crate::{Tween, Tweens};

    let mut world = World::default();
    let long = format!("W{}", "x".repeat(4095));
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let wide = (0..4000).map(|f| number(format!("f{f}"))).collect();
    world.declare(&long, "", wide).expect("declared");
    let tweened = world.spawn(());
    world.add_default(tweened, &long).expect("added");
    let tweens = (1..4000).map(|f| Tween::new(&long, &format!("f{f}"), 0.0, 1.0, 1.0));
    let tweens = Tweens(tweens.collect());
    world.insert(tweened, tweens).expect("alive");
    let mut host = Host::new(None).expect("Luau starts");
    host.lua.globals().raw_set("long", long).expect("a global");
    // The handles are made once, before the loop.
    let looped = "local e, W = ..., gg.component(long)\n\
                  for i = 1, 200 do gg.tween(e, W.f0, 1, 1) end";
    let ran = called::<()>(&mut host, &mut world, looped, of(tweened));
    assert!(over(&ran), "{ran:?}");
}

/// `gg.add` and `gg.spawn` pay first for each field of the type they make at its default, and
/// build it finding each field at its place: an add or a spawn of a type of 4,000 fields compares
/// a name or two a field, and a loop of adds runs past its budget.
///
/// Where they paid for their arguments alone, the loop made 800,000 fields. Where each build
/// sought each field among the type's, a call compared 16 million names.
#[test]
fn an_add_pays_for_the_type_s_fields() {
    use crate::reflect::PICKED;

    let mut world = World::default();
    let number = |name: String| (Ident::Owned(name), Kind::Number, Value::F64(0.0));
    let wide = (0..4000).map(|f| number(format!("f{f}"))).collect();
    world.declare("Wide", "", wide).expect("declared");
    let mut host = Host::new(None).expect("Luau starts");
    for call in [
        "gg.add(gg.spawn({}), \"Wide\")",
        "gg.add(gg.spawn({}), \"Wide\", { f3999 = 1 })",
        "gg.spawn({ Wide = { f7 = 2 } })",
    ] {
        PICKED.set(0);
        called::<()>(&mut host, &mut world, call, ()).expect("made");
        let picked = PICKED.get();
        assert!(picked <= 4 * 4000, "{call}: {picked} names compared");
    }
    let e = world.spawn(());
    let call = "pcall(gg.add, gg.spawn({}), \"Wide\")";
    assert!(loops_past(&mut host, &mut world, call, 200, e));
}

/// `gg.need` pays first for the needs it looks among: a loop of it on an entity of 20,000 needs
/// runs past its budget. Where it paid for its name alone, the loop compared 4 million names.
#[test]
fn a_need_pays_for_the_needs() {
    use crate::{Need, Needs};

    let mut world = World::default();
    let need = |n| Need {
        name: format!("n{n}"),
        ..Need::default()
    };
    let needs = Needs {
        needs: (0..20_000).map(need).collect(),
    };
    let e = world.spawn(needs);
    let mut host = Host::new(None).expect("Luau starts");
    assert!(loops_past(
        &mut host,
        &mut world,
        "gg.need(e, \"n\")",
        200,
        e
    ));
}

/// A tick's scripts find a grid made, whether a frame drew it or not, so a paint pays alike: a
/// paint of a few cells on a grid of 1,024 by 1,024 a scene loaded unmade fits its tick in a world
/// no frame drew, as in one a frame drew. A paint after the script changed the grid's seed, in
/// the same tick, pays for making the grid again, and runs past a mod's budget.
///
/// Where the paint found the grid as the frames left it, the undrawn world's paint paid for making
/// it, and failed its tick, so a headless peer or a replay failed where the windowed run went on.
#[test]
fn drawn_and_undrawn_worlds_pay_alike() {
    use crate::{Sand, SandForm, SandShape, Transform};

    let logged = crate::testing::logged();
    let painter = "local Painter = gg.declare(\"Painter\", { reseed = false })\n\
                   local Sand = gg.component(\"Sand\")\n\
                   function Painter.tick(entity)\n\
                   \x20   if entity[Painter.reseed] then gg.each(\"Sand\")[1][Sand.seed] = 7 end\n\
                   \x20   gg.paint_sand(vector.create(1.5, -1.5, 0), 1, \"sand\")\n\
                   end\n\
                   return Painter\n";
    let shapes = vec![SandShape {
        material: "sand".to_owned(),
        form: SandForm::Rect {
            x: 0,
            y: 512,
            width: 1024,
            height: 512,
        },
        ..SandShape::default()
    }];
    for drawn in [true, false] {
        let dir = Scratch::new("luau-drawn-alike");
        let (mut cx, mut scripts) = loaded(&dir, &[("scripts/painter.luau", painter)]);
        scripts.host.borrow_mut().limit_budget();
        let world = cx.world_mut();
        // As a scene loads it: its shapes without its cells.
        let grid = Sand {
            shapes: shapes.clone(),
            ..Sand::new(1024, 1024, sand_materials())
        };
        let grid = Sand {
            cells: crate::SandCells::default(),
            ..grid
        };
        world.spawn((Transform::IDENTITY, grid));
        let entity = world.spawn(());
        world.add_default(entity, "Painter").expect("added");
        if drawn {
            crate::sand::fill(world);
        }
        let _ = logged.codes.try_iter().count();
        scripts.run(cx.world_mut());
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.is_empty(), "drawn {drawn}: {codes:?}");
        let set = cx
            .world_mut()
            .set_field(entity, "Painter", "reseed", &Value::Bool(true));
        set.expect("set");
        scripts.run(cx.world_mut());
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["script.error"], "drawn {drawn}, reseeded");
    }
}

/// A mod's type that hears happenings skips in O(1) when it has no entities, and when populated
/// pays deterministically for `min(n_rows, n_happenings)` before matching.
#[test]
fn a_mod_s_walk_of_happenings_pays_first() {
    use crate::grant::Grant;
    use crate::happenings::Happening;

    let logged = crate::testing::logged();
    let mut world = World::default();
    let grant = Grant::parse(["read"]).expect("a grant");
    let held = Held::new("hearer".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    for t in 0..100 {
        let text =
            format!("local H = gg.declare(\"H{t}\", {{}})\nfunction H.crafted() end\nreturn H");
        let path = format!("scripts/h{t}.luau");
        modded.load(&mut world, &path, text).expect("loads");
    }
    world.listen();
    let machine = world.spawn(());
    for _ in 0..50_000 {
        world.happened(Happening::Crafted { machine });
    }
    world.turn_happenings();
    let _ = logged.codes.try_iter().count();
    modded.run(&mut world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "zero-row types skip in O(1): {codes:?}");
    assert_eq!(modded.shared.budget.get(), BUDGET);

    // Populated types pay `hooks::passed(min(n_rows, n_happenings))` and fail past budget.
    for _ in 0..40 {
        let holder = world.spawn(());
        for t in 0..100 {
            world.add_default(holder, &format!("H{t}")).expect("added");
        }
    }
    for _ in 0..50_000 {
        world.happened(Happening::Crafted { machine });
    }
    world.turn_happenings();
    modded.shared.whole = 500;
    let _ = logged.codes.try_iter().count();
    modded.run(&mut world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.contains(&"script.error".to_owned()), "{codes:?}");
}

/// An event's delivery pays from the call that receives it for the table it makes, before it's
/// made, and a mod's type pays for its walk of the tick's events before it walks. A `removed`
/// hook's table pays as it's made too.
///
/// - A game's type given an event of 40,000 fields fails its `received` past a mod's budget.
/// - A mod's hundred types that receive, among 50,000 events none of them is sent, run past the
///   mod's budget.
/// - A mod's type of 2,000 fields taken from 20 entities runs past the mod's budget in its
///   `removed` hooks.
///
/// Where the engine made these unpaid, every hook ran.
#[test]
fn deliveries_pay_where_they_re_made() {
    use crate::grant::Grant;

    let logged = crate::testing::logged();
    let codes = || logged.codes.try_iter().collect::<Vec<String>>();
    // A game's type sent a wide event.
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    host.limit_budget();
    let heard = "local Heard = gg.declare(\"Heard\", { heard = false })\n\
                 function Heard.received(entity, name, event) entity[Heard.heard] = true end\n\
                 return Heard";
    host.load(&mut world, "scripts/heard.luau", heard.to_owned())
        .expect("loads");
    let listener = world.spawn(());
    world.add_default(listener, "Heard").expect("added");
    host.run(&mut world);
    let wide = (0..40_000)
        .map(|f| (Ident::Owned(format!("f{f:05}")), Value::F64(0.0)))
        .collect();
    world
        .send_value(listener, "wide", Value::Struct(wide))
        .expect("sent");
    world.turn_events();
    let _ = codes();
    host.run(&mut world);
    assert_eq!(codes(), ["script.error"], "a game's type");
    let heard = world
        .get_field(listener, "Heard", "heard")
        .expect("a field");
    assert_eq!(heard, Value::Bool(false));

    // A mod's types walking events sent to none of them: 0-row types skip in O(1), while
    // populated types pay `hooks::passed(min(n_rows, n_events))` and fail past budget.
    let mut world = World::default();
    let grant = Grant::parse(["read"]).expect("a grant");
    let held = Held::new("listener".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    for t in 0..100 {
        let text =
            format!("local R = gg.declare(\"R{t}\", {{}})\nfunction R.received() end\nreturn R");
        let path = format!("scripts/r{t}.luau");
        modded.load(&mut world, &path, text).expect("loads");
    }
    let other = world.spawn(());
    for _ in 0..50_000 {
        let sent = world.send_value(other, "e", Value::Struct(Vec::new()));
        sent.expect("sent");
    }
    world.turn_events();
    let _ = codes();
    modded.run(&mut world);
    assert!(codes().is_empty(), "zero-row types skip in O(1)");
    assert_eq!(modded.shared.budget.get(), BUDGET);
    for _ in 0..40 {
        let holder = world.spawn(());
        for t in 0..100 {
            world.add_default(holder, &format!("R{t}")).expect("added");
        }
    }
    for _ in 0..50_000 {
        let sent = world.send_value(other, "e", Value::Struct(Vec::new()));
        sent.expect("sent");
    }
    world.turn_events();
    modded.shared.whole = 500;
    let _ = codes();
    modded.run(&mut world);
    assert!(
        codes().contains(&"script.error".to_owned()),
        "populated mod walks pay first"
    );

    // A mod's wide type leaving entities.
    let mut world = World::default();
    let grant = Grant::parse(["read"]).expect("a grant");
    let held = Held::new("mourner".to_owned(), grant);
    let mut modded = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    let mourner = "local t = {} for i = 1, 2000 do t[\"f\" .. i] = 0 end\n\
                   local Gone = gg.declare(\"Gone\", t)\n\
                   function Gone.removed(entity, last) end\n\
                   return Gone";
    let loaded = modded.load(&mut world, "scripts/gone.luau", mourner.to_owned());
    loaded.expect("loads");
    let mourned: Vec<Entity> = (0..20).map(|_| world.spawn(())).collect();
    for &entity in &mourned {
        world.add_default(entity, "Gone").expect("added");
    }
    modded.run(&mut world);
    for &entity in &mourned {
        world.remove_named(entity, "Gone").expect("taken");
    }
    let _ = codes();
    modded.run(&mut world);
    assert_eq!(codes(), ["script.error"], "a mod's removed hooks");
}

/// A `removed` hook's table, for a type a reload changed since the component was taken, pays for
/// the bytes of the names it sorts and seeks: a mod's hooks for 10 entities, of a type reloaded
/// with 1,000 fields of 1 KiB names alike but for their last bytes, run past the mod's budget.
/// With as many short names, the hooks run.
///
/// Where each paid for its comparisons alone, the hooks' sorts compared some 100 MB of names.
#[test]
fn a_removed_hook_after_a_reload_pays_for_the_names_it_sorts() {
    use crate::grant::Grant;

    for (long, expected) in [(true, vec!["script.error"]), (false, Vec::new())] {
        let logged = crate::testing::logged();
        let mut world = World::default();
        let held = Held::new(
            "mourner".to_owned(),
            Grant::parse(["read"]).expect("a grant"),
        );
        let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        let hook = "function Gone.removed(entity, last) end\nreturn Gone";
        let first = format!("local Gone = gg.declare(\"Gone\", {{ a = 0 }})\n{hook}");
        host.load(&mut world, "scripts/gone.luau", first)
            .expect("loads");
        let gone: Vec<Entity> = (0..10).map(|_| world.spawn(())).collect();
        for &entity in &gone {
            world.add_default(entity, "Gone").expect("added");
        }
        host.run(&mut world);
        for &entity in &gone {
            world.remove_named(entity, "Gone").expect("taken");
        }
        let name = match long {
            true => "string.rep(\"f\", 1024) .. i",
            false => "\"f\" .. i",
        };
        let second = format!(
            "local t = {{ a = 0 }}\nfor i = 1, 1000 do t[{name}] = 0 end\n\
             local Gone = gg.declare(\"Gone\", t)\n{hook}"
        );
        host.load(&mut world, "scripts/gone.luau", second)
            .expect("reloads");
        let _ = logged.codes.try_iter().count();
        host.run(&mut world);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, expected, "long names: {long}");
    }
}

/// `gg.find_path` pays for its search's steps, and stops where its budget would: a loop of
/// searches that close every polygon of a navmesh of hundreds runs past its budget, and one
/// search fits.
///
/// Where a search cost one interrupt, the loop closed hundreds of thousands of polygons.
#[test]
fn a_path_s_search_pays_for_its_steps() {
    use crate::{BodyType, BoxCollider3D, NavMeshVolume, RigidBody3D, Transform};

    let mut world = World::default();
    let fixed = || RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let slab = |x: f64, z: f64, scale: Vec3| Transform {
        translation: DVec3::new(x, -0.5, z),
        scale,
        ..Transform::IDENTITY
    };
    let floor = slab(0.0, 0.0, Vec3::new(40.0, 1.0, 40.0));
    world.spawn((floor, fixed(), BoxCollider3D::default()));
    // Pillars that cut the floor into many polygons.
    for x in 0..12 {
        for z in 0..12 {
            let (x, z) = (f64::from(x) * 3.0 - 16.5, f64::from(z) * 3.0 - 16.5);
            let pillar = Transform::from_xyz(x, 1.0, z);
            world.spawn((pillar, fixed(), BoxCollider3D::default()));
        }
    }
    // An island no path reaches, so a search to it closes every polygon of the floor.
    let island = slab(60.0, 0.0, Vec3::new(4.0, 1.0, 4.0));
    world.spawn((island, fixed(), BoxCollider3D::default()));
    let volume = NavMeshVolume {
        size: Vec3::new(90.0, 4.0, 44.0),
        ..NavMeshVolume::default()
    };
    world.spawn((Transform::from_xyz(20.0, 0.0, 0.0), volume));
    let mut host = Host::new(None).expect("Luau starts");
    let ends = "local from, to = vector.create(-19, 0, -19), vector.create(60, 0, 0)\n";
    let once = format!("{ends}return gg.find_path(from, to)");
    let found: Option<mlua::Table> = called(&mut host, &mut world, &once, ()).expect("one fits");
    assert!(found.is_none(), "no path reaches the island");
    let looped = format!("{ends}for i = 1, 2000 do local p = gg.find_path(from, to) end");
    let ran = called::<()>(&mut host, &mut world, &looped, ());
    assert!(over(&ran), "{ran:?}");
}

/// A game's `gg.find_path` plans on the colliders as they are at each search: after a script moves
/// a wall between a path's ends, its next search in the same pass goes round it. A mod's goes
/// through, on the navmesh its first search in the pass left, and its next pass's goes round.
#[test]
fn a_game_s_paths_see_its_own_moves_at_once() {
    use crate::{BodyType, BoxCollider3D, NavMeshVolume, RigidBody3D, Transform};

    let fixed = || RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let placed = |x: f64, y: f64, scale: Vec3| Transform {
        translation: DVec3::new(x, y, 0.0),
        scale,
        ..Transform::IDENTITY
    };
    let held = Held::new("walls".to_owned(), Grant::all());
    for (held, after) in [(None, true), (Some((held, 1 << 26)), false)] {
        let mut host = Host::new(held).expect("Luau starts");
        let mut world = World::default();
        let floor = placed(0.0, -0.5, Vec3::new(20.0, 1.0, 20.0));
        world.spawn((floor, fixed(), BoxCollider3D::default()));
        // A wall far from the floor.
        let wall = placed(60.0, 1.0, Vec3::new(1.0, 2.0, 10.0));
        let wall = world.spawn((wall, fixed(), BoxCollider3D::default()));
        let volume = NavMeshVolume {
            size: Vec3::new(22.0, 4.0, 22.0),
            ..NavMeshVolume::default()
        };
        world.spawn((Transform::IDENTITY, volume));
        let corners = "local function corners()\n\
                return #gg.find_path(vector.create(-5, 0, 0), vector.create(5, 0, 0))\n\
            end\n";
        let moving = format!(
            "{corners}local wall = ...\n\
             local before = corners()\n\
             wall[gg.component(\"Transform\").translation] = vector.create(0, 1, 0)\n\
             return before, corners()"
        );
        let (before, then): (usize, usize) =
            called(&mut host, &mut world, &moving, of(wall)).expect("paths");
        assert_eq!(before, 1, "straight");
        assert_eq!(then > 1, after, "{then} corners in the same pass");
        let next = format!("{corners}return corners()");
        let next: usize = called(&mut host, &mut world, &next, ()).expect("a path");
        assert!(next > 1, "{next} corners in the next pass");
    }
}

/// A game's own scripts spawn past a mod's 512 entities in one tick without error.
#[test]
fn game_scripts_spawn_past_a_mod_s_cap_in_one_tick() {
    let logged = crate::testing::logged();
    let mut cx = Context::seeded(1);
    cx.world_mut().register::<Mover>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    let script = "local Crowd = gg.declare(\"Crowd\", {})\n\
                  function Crowd.tick()\n\
                      for i = 1, 600 do gg.spawn({ Mover = {} }) end\n\
                      for i = 1, 20 do gg.post_job(i, 0, 0) end\n\
                  end\n\
                  return Crowd";
    host.load(cx.world_mut(), "scripts/crowd.luau", script.to_owned())
        .expect("loads");
    let driver = cx.world_mut().spawn(());
    cx.world_mut().add_default(driver, "Crowd").expect("added");
    let _ = logged.codes.try_iter().count();
    host.run(cx.world_mut());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "{codes:?}");
    assert_eq!(cx.world_mut().query::<&Mover>().count(), 600);
    assert_eq!(cx.world_mut().query::<&crate::Job>().count(), 20);
}

/// A mod's calls share 512 entity spawns a tick across `gg.spawn`, `gg.post_job` and
/// `gg.post_haul`, failing past 512 with `mod.spawns`, and each tick starts at 512 again.
/// Pre-checks that refuse a call before it spawns consume none of the 512.
#[test]
fn a_mod_spawns_at_most_512_entities_a_tick() {
    use crate::grant::Grant;
    use crate::{Job, Stock, Transform};

    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    world.register::<Mover>().expect("described");
    let from = world.spawn((Transform::from_xyz(0.5, -0.5, 0.0), Stock::default()));
    let into = world.spawn((Transform::from_xyz(2.5, -0.5, 0.0), Stock::default()));
    let bare = world.spawn(Transform::IDENTITY);

    let held = Held::new("spawner".to_owned(), Grant::all());
    let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    let tick = "local Cap = gg.declare(\"Cap\", {\n\
                    from = gg.entity,\n\
                    into = gg.entity,\n\
                    bare = gg.entity,\n\
                    made = 0,\n\
                    last = \"\",\n\
                })\n\
                function Cap.tick(entity)\n\
                    local from, into, bare = entity[Cap.from], entity[Cap.into], entity[Cap.bare]\n\
                    -- Refused pre-checks take no spawns.\n\
                    local ok, err = pcall(gg.spawn, {}, { prefab = \"missing.prefab\" })\n\
                    assert(not ok and string.find(err, \"[asset.no_prefab]\", 1, true), err)\n\
                    local ok2, err2 = pcall(gg.post_haul, bare, into, 1, 0)\n\
                    assert(not ok2 and string.find(err2, \"[script.bad_argument]\", 1, true), err2)\n\
                    local count = 0\n\
                    for i = 1, 510 do\n\
                        gg.spawn({ Mover = {} })\n\
                        count += 1\n\
                    end\n\
                    gg.post_job(1, 2, 0)\n\
                    gg.post_haul(from, into, 1, 0)\n\
                    count += 2\n\
                    for _, extra in {\n\
                        function() gg.spawn({ Mover = {} }) end,\n\
                        function() gg.post_job(3, 4, 0) end,\n\
                        function() gg.post_haul(from, into, 1, 0) end,\n\
                    } do\n\
                        local pass, why = pcall(extra)\n\
                        assert(not pass and string.find(why, \"[mod.spawns]\", 1, true), tostring(why))\n\
                        entity[Cap.last] = why\n\
                    end\n\
                    entity[Cap.made] += count\n\
                end\n\
                return Cap";
    host.load(world, "spawner/cap.luau", tick.to_owned())
        .expect("loads");
    let driver = world.spawn(());
    world.add_default(driver, "Cap").expect("added");
    for (field, target) in [("from", from), ("into", into), ("bare", bare)] {
        let value = Value::Option(Some(Box::new(Value::Entity(target))));
        world.set_field(driver, "Cap", field, &value).expect("set");
    }

    let logged = crate::testing::logged();
    let _ = logged.codes.try_iter().count();
    host.run(world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "first tick: {codes:?}");
    assert_eq!(
        world.get_field(driver, "Cap", "made").expect("made"),
        Value::F64(512.0)
    );
    assert_eq!(world.query::<&Mover>().count(), 510);
    assert_eq!(world.query::<&Job>().count(), 2);

    // The next tick refills the mod's 512 spawns.
    host.run(world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "second tick: {codes:?}");
    assert_eq!(
        world.get_field(driver, "Cap", "made").expect("made"),
        Value::F64(1024.0)
    );
    assert_eq!(world.query::<&Mover>().count(), 1020);
    assert_eq!(world.query::<&Job>().count(), 4);
}

/// A prefab whose tree would take a mod past 512 spawns in a tick is undone in full, leaves 0
/// spawns for the rest of that tick so smaller spawns can't churn on, and spawns on the next tick.
#[test]
fn a_prefab_past_a_mod_s_spawn_cap_undoes_its_tree_and_ends_the_tick_s_spawns() {
    use crate::Name;
    use crate::grant::Grant;

    let dir = Scratch::new("luau-mod-prefab-spawns");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.world_mut().register::<Mover>().expect("described");
    let trio = "(entities: {\
                \"0000000000000a01\": (Name: (\"Root\")), \
                \"0000000000000a02\": (Name: (\"Mid\"), Parent: (\"0000000000000a01\")), \
                \"0000000000000a03\": (Name: (\"Leaf\"), Parent: (\"0000000000000a02\"))\
                })\n";
    fs::create_dir_all(dir.0.join("prefabs")).expect("a directory");
    let file = dir.0.join("prefabs").join("trio.prefab");
    fs::write(&file, trio).expect("written");
    cx.add_prefab("trio", &file).expect("loaded");

    let held = Held::new("builder".to_owned(), Grant::all());
    let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    let script = "local Build = gg.declare(\"Build\", { step = 0 })\n\
                  function Build.tick(entity)\n\
                      entity[Build.step] += 1\n\
                      if entity[Build.step] == 1 then\n\
                          -- 3 + 508 = 511 entities spawned: 1 spawn left, not enough for 3.\n\
                          gg.spawn({}, { prefab = \"prefabs/trio.prefab\" })\n\
                          for i = 1, 508 do gg.spawn({ Mover = {} }) end\n\
                          local ok, err = pcall(gg.spawn, {}, { prefab = \"prefabs/trio.prefab\" })\n\
                          assert(not ok and string.find(err, \"[mod.spawns]\", 1, true), tostring(err))\n\
                          -- The failed prefab zeroed what remained, so a single spawn fails too.\n\
                          gg.spawn({ Mover = {} })\n\
                      else\n\
                          gg.spawn({}, { prefab = \"prefabs/trio.prefab\" })\n\
                      end\n\
                  end\n\
                  return Build";
    let world = cx.world_mut();
    host.load(world, "builder/build.luau", script.to_owned())
        .expect("loads");
    let driver = world.spawn(());
    world.add_default(driver, "Build").expect("added");
    let base = world.entities(None).expect("listed").count();

    let logged = crate::testing::logged();
    let _ = logged.codes.try_iter().count();
    host.run(world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["script.error"], "uncaught 512th attempt failed");
    // Only the first trio (3) and the 508 singles remain; the second trio was despawned whole.
    assert_eq!(world.query::<&Name>().count(), 3);
    assert_eq!(world.query::<&Mover>().count(), 508);
    assert_eq!(world.entities(None).expect("listed").count(), base + 511);

    // Next tick resets to 512, so the 3-entity prefab spawns cleanly.
    host.run(world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "warned once until reload: {codes:?}");
    assert_eq!(world.query::<&Name>().count(), 6);
    assert_eq!(world.entities(None).expect("listed").count(), base + 514);
}

/// A folder's scripts may reference components declared in scripts whose paths sort later,
/// including top-level field handles, `{ on = ... }` riders, and mutual cycles. So may the modules
/// they require.
#[test]
fn script_folders_resolve_forward_and_mutual_component_references() {
    let dir = Scratch::new("luau-order-free");
    let (mut cx, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    fs::create_dir_all(&scripts).expect("a directory");

    // `a_builder.luau` sorts before `z_blueprint.luau`, reads a top-level handle `Blueprint.cost`,
    // and rides on `Blueprint`.
    fs::write(
        scripts.join("a_builder.luau"),
        "local Blueprint = gg.component(\"Blueprint\")\n\
         local COST = Blueprint.cost\n\
         local Builder = gg.declare(\"Builder\", { total = 0 }, { on = \"Blueprint\" })\n\
         function Builder.tick(entity)\n\
             entity[Builder.total] = entity[Blueprint.cost] + (if COST ~= nil then 10 else 0)\n\
         end\n\
         return Builder\n",
    )
    .expect("written");
    fs::write(
        scripts.join("z_blueprint.luau"),
        "local Blueprint = gg.declare(\"Blueprint\", { cost = 7 })\n\
         return Blueprint\n",
    )
    .expect("written");

    // `b_score.luau` sorts before the cycle below, which its module needs but isn't part of.
    fs::write(
        scripts.join("b_score.luau"),
        "assert(require(\"./o_rules\").x)\nreturn gg.declare(\"Score\", {})\n",
    )
    .expect("written");
    fs::write(
        scripts.join("o_rules.luau"),
        "return { x = gg.component(\"Ping\").x }\n",
    )
    .expect("written");
    // Mutual cycle: `m_ping.luau` and `n_pong.luau` call `gg.component` on each other.
    fs::write(
        scripts.join("m_ping.luau"),
        "local Pong = gg.component(\"Pong\")\n\
         local Ping = gg.declare(\"Ping\", { x = 3 })\n\
         function Ping.tick(entity)\n\
             if gg.has(entity, \"Pong\") then\n\
                 entity[Ping.x] += entity[Pong.y]\n\
             end\n\
         end\n\
         return Ping\n",
    )
    .expect("written");
    fs::write(
        scripts.join("n_pong.luau"),
        "local Ping = gg.component(\"Ping\")\n\
         local Pong = gg.declare(\"Pong\", { y = 4 })\n\
         function Pong.tick(entity)\n\
             if gg.has(entity, \"Ping\") then\n\
                 entity[Pong.y] += entity[Ping.x]\n\
             end\n\
         end\n\
         return Pong\n",
    )
    .expect("written");

    let mut host = Scripts::new().expect("Luau starts");
    let declared = host.load_folder(&mut cx, &scripts).expect("loaded");
    assert_eq!(declared, ["Builder", "Score", "Ping", "Pong", "Blueprint"]);

    let world = cx.world_mut();
    let plan = world.spawn(());
    world.add_default(plan, "Blueprint").expect("added");
    let pair = world.spawn(());
    world.add_default(pair, "Ping").expect("added");
    world.add_default(pair, "Pong").expect("added");
    host.run(world);

    let builder_id = world.component_named("Builder").expect("declared");
    assert!(world.has(plan, builder_id), "rider attached");
    assert_eq!(
        world
            .field_at(plan, builder_id, 0)
            .expect("total")
            .to_value(),
        crate::reflect::Value::F64(17.0)
    );
    let ping_id = world.component_named("Ping").expect("declared");
    let pong_id = world.component_named("Pong").expect("declared");
    assert_eq!(
        world.field_at(pair, ping_id, 0).expect("x").to_value(),
        crate::reflect::Value::F64(7.0)
    );
    assert_eq!(
        world.field_at(pair, pong_id, 0).expect("y").to_value(),
        crate::reflect::Value::F64(11.0)
    );
}

/// Optional entity fields take `gg.entity` as none (like `nil`) in writes, `gg.spawn`, and
/// `gg.add`.
#[test]
fn setting_an_optional_entity_field_to_gg_entity_clears_it() {
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let script = "local Link = gg.declare(\"Link\", { target = gg.entity })\n\
                  function Link.tick(entity)\n\
                      local other = gg.spawn({ Link = { target = gg.entity } })\n\
                      assert(other[Link.target] == nil)\n\
                      entity[Link.target] = other\n\
                      assert(entity[Link.target] == other)\n\
                      entity[Link.target] = gg.entity\n\
                      assert(entity[Link.target] == nil)\n\
                      gg.despawn(other)\n\
                  end\n\
                  return Link\n";
    host.load(&mut world, "scripts/link.luau", script.to_owned())
        .expect("loads");
    let e = world.spawn(());
    world.add_default(e, "Link").expect("added");
    let logged = crate::testing::logged();
    let _ = logged.codes.try_iter().count();
    host.run(&mut world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "no script.error: {codes:?}");
    let link_id = world.component_named("Link").expect("declared");
    assert_eq!(
        world.field_at(e, link_id, 0).expect("target").to_value(),
        crate::reflect::Value::Option(None)
    );
}

/// A script gives a light a range as it spawns it, reads it, and sets it, nil for none. A range
/// that isn't a number is refused.
#[test]
fn a_script_sets_a_lights_range() {
    let mut world = World::default();
    world.register::<crate::Light>().expect("registered");
    let mut host = Host::new(None).expect("Luau starts");
    let script = "local Light = gg.component(\"Light\")\n\
                  local Torch = gg.declare(\"Torch\", {})\n\
                  function Torch.tick(entity)\n\
                      assert(entity[Light.range] == nil)\n\
                      entity[Light.range] = 2.5\n\
                      assert(entity[Light.range] == 2.5)\n\
                      assert(not pcall(function() entity[Light.range] = \"far\" end))\n\
                      local lit = gg.spawn({ Light = { kind = \"Point\", range = 6 } })\n\
                      assert(lit[Light.range] == 6)\n\
                      lit[Light.range] = nil\n\
                      assert(lit[Light.range] == nil)\n\
                  end\n\
                  return Torch\n";
    host.load(&mut world, "scripts/torch.luau", script.to_owned())
        .expect("loads");
    let torch = world.spawn((crate::Light::default(),));
    world.add_default(torch, "Torch").expect("added");
    let logged = crate::testing::logged();
    let _ = logged.codes.try_iter().count();
    host.run(&mut world);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.is_empty(), "no script.error: {codes:?}");
    let light = world.get::<crate::Light>(torch).expect("lit");
    assert_eq!(light.range, Some(2.5));
}

/// `gg.tile_seen` finds the raised terrace tile drawn at a world-space point, requires
/// `read:TileWorld` for mods when a `TileWorld` exists, and pays for the generator's digest.
#[test]
fn tile_seen_picks_raised_terraces_and_charges_generator_digest() {
    use crate::grant::Grant;
    use crate::{TerrainGen, Tile, TileWorld, Transform};
    use gg_core::math::DVec3;

    let mut world = World::default();
    let terrain = TerrainGen {
        terraces: vec![0.25, 0.5, 0.75],
        ..TerrainGen::default()
    };
    let tiles = TileWorld {
        cliffs: Some(Tile::new('^', 0)),
        ..TileWorld::default()
    };
    let ground = world.spawn((
        Transform::from_translation(DVec3::new(10.0, 20.0, 0.0)),
        tiles,
        terrain.clone(),
    ));

    // Find a column and row where the generator produces level >= 1 so `tile_seen` differs from
    // `tile_at` at the raised screen position.
    let mut raised = None;
    'search: for col in -32..32 {
        for row in -32..32 {
            let (level, _) = world
                .get::<TileWorld>(ground)
                .expect("tiles")
                .level(Some(&terrain), [col, row]);
            if level >= 1 {
                let drawn_local = TileWorld::middle([col, row])
                    + gg_core::math::DVec2::new(0.0, f64::from(level));
                let seen = world
                    .get::<TileWorld>(ground)
                    .expect("tiles")
                    .tile_seen(Some(&terrain), drawn_local);
                let flat = TileWorld::tile_at(drawn_local);
                if seen != flat {
                    raised = Some((drawn_local, seen.expect("seen"), flat.expect("flat")));
                    break 'search;
                }
            }
        }
    }
    let (drawn_local, seen_tile, flat_tile) = raised.expect("a raised terrace tile");
    let world_pt = gg_core::math::Vec3::new(
        (drawn_local.x + 10.0) as f32,
        (drawn_local.y + 20.0) as f32,
        0.0,
    );

    let mut host = Host::new(None).expect("Luau starts");
    let code = format!(
        "local p = vector.create({}, {}, 0)\n\
         local sx, sy = gg.tile_seen(p)\n\
         local fx, fy = gg.tile_at(vector.create({}, {}, 0))\n\
         return sx, sy, fx, fy",
        world_pt.x, world_pt.y, drawn_local.x as f32, drawn_local.y as f32
    );
    let (sx, sy, fx, fy) =
        called::<(f64, f64, f64, f64)>(&mut host, &mut world, &code, ()).expect("called");
    assert_eq!([sx as i64, sy as i64], seen_tile);
    assert_eq!([fx as i64, fy as i64], flat_tile);

    // Mod without `read:TileWorld` is refused when a `TileWorld` is in the world.
    let ungranted = Held::new("blind".to_owned(), Grant::default());
    let mut denied_host = Host::new(Some((ungranted, 1 << 24))).expect("Luau starts");
    let denied = called::<(f64, f64)>(
        &mut denied_host,
        &mut world,
        "return gg.tile_seen(vector.create(0, 0, 0))",
        (),
    );
    assert_eq!(code_of(&denied), Some("mod.ungranted"));

    // Mod with `read:TileWorld` succeeds and spends interrupts for `tiles_placed` + `digested`.
    let granted = Held::new(
        "seer".to_owned(),
        Grant::parse(["read:TileWorld"]).expect("grant"),
    );
    let mut allowed_host = Host::new(Some((granted, 1 << 24))).expect("Luau starts");
    let before = allowed_host.shared.budget.get();
    let (mx, my) = called::<(f64, f64)>(
        &mut allowed_host,
        &mut world,
        &format!(
            "return gg.tile_seen(vector.create({}, {}, 0))",
            world_pt.x, world_pt.y
        ),
        (),
    )
    .expect("granted");
    let spent = before - allowed_host.shared.budget.get();
    assert_eq!([mx as i64, my as i64], seen_tile);
    assert!(spent >= 2, "paid placement and digest: {spent}");
}

/// A joiner loads two scripts that name each other's components as its host's folder loaded them:
/// by path, though the host lists them by component.
#[test]
fn a_joiner_takes_scripts_that_need_each_other_in_its_hosts_order() {
    let dir = Scratch::new("luau-take-pair-host");
    let (mut host, _) = loaded(&dir, &[]);
    let scripts = dir.0.join("scripts");
    let a = "local Ant = gg.component(\"Ant\")\nreturn gg.declare(\"Zed\", { x = 1 })\n";
    let b = "local x = gg.component(\"Zed\").x\nreturn gg.declare(\"Ant\", { y = 1 })\n";
    for (name, text) in [("a.luau", a), ("b.luau", b)] {
        fs::write(scripts.join(name), text).expect("written");
    }
    let mut ran = Scripts::new().expect("Luau starts");
    ran.load_folder(&mut host, &scripts).expect("loaded");
    let applied = host.script.hosts.applied();
    assert_eq!(applied.len(), 2);

    let dir = Scratch::new("luau-take-pair-joiner");
    let (mut joiner, _) = loaded(&dir, &[]);
    let mut ran = Scripts::new().expect("Luau starts");
    let empty = dir.0.join("scripts");
    ran.load_folder(&mut joiner, empty)
        .expect("an empty folder");
    let mut world = std::mem::take(joiner.world_mut());
    joiner.script.take(&mut world, Some(&applied), &[], true);
    assert_eq!(joiner.script.hosts.applied(), applied);
}

/// `Hosts::take` resolves mutually-referencing scripts, and a module that requires a later one, on
/// a joiner lacking them on disk. It drops what only the joiner has.
///
/// A failing `Scripts::load_files` batch rolls back earlier scripts, modules, and declared types
/// cleanly.
#[test]
fn hosts_take_resolves_mutual_scripts_and_failed_load_files_rolls_back() {
    let host_dir = Scratch::new("luau-take-host");
    let (mut host_cx, _) = loaded(&host_dir, &[]);
    let host_scripts_dir = host_dir.0.join("scripts");
    fs::create_dir_all(&host_scripts_dir).expect("dir");
    // Module `a_helpers.luau` calls `gg.component("Pong")` before `n_pong.luau` declares `"Pong"`,
    // while `n_pong.luau` `require`s `./a_helpers` (so modules must stay ahead of scripts in
    // `Hosts::take` on a diskless joiner).
    fs::write(
        host_scripts_dir.join("a_helpers.luau"),
        "local Base = require(\"./b_base\")\n\
         local Pong = gg.component(\"Pong\")\n\
         return { read_y = function(entity) return entity[Pong.y] + Base.none end }\n",
    )
    .expect("written");
    // The module sorts after the one that requires it, and reads a field of a component a script
    // declares.
    fs::write(
        host_scripts_dir.join("b_base.luau"),
        "assert(gg.component(\"Drop\").size)\nreturn { none = 0 }\n",
    )
    .expect("written");
    fs::write(
        host_scripts_dir.join("k_drop.luau"),
        "return gg.declare(\"Drop\", { size = 1 })\n",
    )
    .expect("written");
    fs::write(
        host_scripts_dir.join("m_ping.luau"),
        "local Pong = gg.component(\"Pong\")\n\
         local Ping = gg.declare(\"Ping\", { x = 3 })\n\
         function Ping.tick(entity)\n\
             if gg.has(entity, \"Pong\") then\n\
                 entity[Ping.x] += entity[Pong.y]\n\
             end\n\
         end\n\
         return Ping\n",
    )
    .expect("written");
    fs::write(
        host_scripts_dir.join("n_pong.luau"),
        "local helpers = require(\"./a_helpers\")\n\
         local Ping = gg.component(\"Ping\")\n\
         local Pong = gg.declare(\"Pong\", { y = 4 })\n\
         function Pong.tick(entity)\n\
             if gg.has(entity, \"Ping\") then\n\
                 entity[Pong.y] = helpers.read_y(entity) + entity[Ping.x]\n\
             end\n\
         end\n\
         return Pong\n",
    )
    .expect("written");

    let mut host_scripts = Scripts::new().expect("Luau starts");
    host_scripts
        .load_folder(&mut host_cx, &host_scripts_dir)
        .expect("host loaded");
    let applied = host_cx.script.hosts.applied();

    // A joiner whose `scripts` folder holds other files: `Ping` in a file the host renamed, which
    // requires a module the host lacks, and at the paths of two of the host's scripts, another
    // component's script and a module.
    let joiner_dir = Scratch::new("luau-take-joiner");
    let (mut joiner_cx, _) = loaded(&joiner_dir, &[]);
    let joiner_scripts_dir = joiner_dir.0.join("scripts");
    fs::create_dir_all(&joiner_scripts_dir).expect("dir");
    for (name, text) in [
        ("m_ping.luau", "return gg.declare(\"Drizzle\", {})\n"),
        ("n_pong.luau", "return { x = 100 }\n"),
        ("old_base.luau", "return require(\"./n_pong\")\n"),
        (
            "old_ping.luau",
            "local Base = require(\"./old_base\")\n\
             return gg.declare(\"Ping\", { x = Base.x })\n",
        ),
    ] {
        fs::write(joiner_scripts_dir.join(name), text).expect("written");
    }
    let mut joiner_scripts = Scripts::new().expect("Luau starts");
    joiner_scripts
        .load_folder(&mut joiner_cx, &joiner_scripts_dir)
        .expect("joiner loaded");
    let logged = crate::testing::logged();
    let mut world = std::mem::take(joiner_cx.world_mut());
    (joiner_cx.script).take(&mut world, Some(&applied), &[], true);
    *joiner_cx.world_mut() = world;
    assert_eq!(joiner_cx.script.hosts.applied(), applied);
    let codes = logged.codes.try_iter().filter(|code| !code.is_empty());
    let codes: Vec<String> = codes.collect();
    let dropped = ["net.scripts_differ"; 2];
    assert_eq!(codes, dropped, "`old_base.luau` and `old_ping.luau`");

    let world = joiner_cx.world_mut();
    let pair = world.spawn(());
    world.add_default(pair, "Ping").expect("Ping declared");
    world.add_default(pair, "Pong").expect("Pong declared");
    joiner_scripts.run(world);
    let ping_id = world.component_named("Ping").expect("Ping");
    let pong_id = world.component_named("Pong").expect("Pong");
    assert_eq!(
        world.field_at(pair, ping_id, 0).expect("x").to_value(),
        crate::reflect::Value::F64(7.0)
    );
    assert_eq!(
        world.field_at(pair, pong_id, 0).expect("y").to_value(),
        crate::reflect::Value::F64(11.0)
    );

    // Failed `load_files` batch rolls back earlier scripts, required modules, and declared types.
    let bad_dir = Scratch::new("luau-rollback-batch");
    let (mut bad_cx, _) = loaded(&bad_dir, &[]);
    let bad_scripts_dir = bad_dir.0.join("scripts");
    fs::create_dir_all(&bad_scripts_dir).expect("dir");
    fs::write(bad_scripts_dir.join("helper.luau"), "return { step = 5 }\n").expect("written");
    let good_path = bad_scripts_dir.join("a_good.luau");
    fs::write(
        &good_path,
        "local helper = require(\"./helper\")\n\
         local Missing = gg.component(\"MissingPeer\")\n\
         local GoodBatch = gg.declare(\"GoodBatch\", { v = helper.step })\n\
         return GoodBatch\n",
    )
    .expect("written");
    let bad_path = bad_scripts_dir.join("b_broken.luau");
    fs::write(
        &bad_path,
        "local MissingPeer = gg.declare(\"MissingPeer\", { v = 1 })\n\
         error(\"boom\")\n\
         return MissingPeer\n",
    )
    .expect("written");

    let mut batch_scripts = Scripts::new().expect("Luau starts");
    let err = batch_scripts
        .load_files(&mut bad_cx, [&good_path, &bad_path])
        .expect_err("failed");
    assert_eq!(err.code().as_str(), "script.bad");
    assert!(
        bad_cx.world().component_named("GoodBatch").is_none(),
        "GoodBatch rolled back"
    );
    assert!(
        bad_cx.world().component_named("MissingPeer").is_none(),
        "MissingPeer rolled back"
    );
    assert!(
        bad_cx.script.hosts.store.borrow().is_empty(),
        "preloaded module rolled back"
    );
    assert!(
        batch_scripts.host.borrow().scripts.is_empty(),
        "host scripts rolled back"
    );
}

/// Repeated `gg.component` calls share the exact same read-only metatable per component type,
/// while reloading or redeclaring the component with different fields invalidates the cached
/// metatable cleanly.
#[test]
fn handle_table_metatables_are_shared_and_invalidated_on_reload() {
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let v1 = "local Spin = gg.declare(\"Spin\", { speed = 1.5 })\n\
              function Spin.tick(entity, dt) end\n\
              return Spin";
    host.load(&mut world, "scripts/spin.luau", v1.to_owned())
        .expect("loads v1");

    // Repeated `gg.component` calls share the exact same metatable.
    let (same, old_spin): (bool, mlua::Table) = called(
        &mut host,
        &mut world,
        "local a = gg.component(\"Spin\")\n\
         local b = gg.component(\"Spin\")\n\
         return getmetatable(a) == getmetatable(b), a",
        (),
    )
    .expect("checked");
    assert!(same, "repeated gg.component shares one metatable");

    // Reloading `Spin` with a new field replaces `Shared::named` and invalidates the registry cache.
    let v2 = "local Spin = gg.declare(\"Spin\", { speed = 1.5, drag = 0.2 })\n\
              function Spin.tick(entity, dt) end\n\
              return Spin";
    host.reload(&mut world, "scripts/spin.luau", v2.to_owned())
        .expect("reloads v2");

    let (changed, reused, err_msg): (bool, bool, String) = called(
        &mut host,
        &mut world,
        "local old_spin = ...\n\
         local c = gg.component(\"Spin\")\n\
         local d = gg.component(\"Spin\")\n\
         local ok, err = pcall(function() return c.missing end)\n\
         assert(not ok)\n\
         return getmetatable(old_spin) ~= getmetatable(c), \
                getmetatable(c) == getmetatable(d), \
                tostring(err)",
        old_spin,
    )
    .expect("after reload");
    assert!(changed, "reload invalidated old cached metatable");
    assert!(reused, "new metatable is shared across subsequent calls");
    assert!(
        err_msg.contains("drag") && err_msg.contains("speed"),
        "updated metatable lists new fields: {err_msg}"
    );
}

/// Ordered map field handles scale cleanly past 5,000 handles and preserve deterministic
/// collision stepping (including wrapping `u32::MAX` past `0`).
#[test]
fn ordered_field_handle_map_scales_and_steps_collisions_deterministically() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::fields::{Handled, bits, field_of, handle_of};

    let mut world = World::default();
    world.register::<Mover>().expect("registered");
    let id = world.component::<Mover>().expect("id");
    let mut fields: BTreeMap<u32, FieldRef> = BTreeMap::new();
    let mut handled: Handled = BTreeMap::new();
    let component: Arc<str> = Arc::from("Massive");

    // Insert 5,500 handles and verify every one resolves back cleanly.
    let mut created = Vec::with_capacity(5_500);
    for i in 0..5_500u32 {
        let name = format!("field_{i:05}");
        let (h, _) = handle_of(
            (&mut fields, &mut handled),
            &component,
            id,
            (i, &name, Field::F64),
            (true, true),
        );
        created.push((h, name, i));
    }
    assert_eq!(fields.len(), 5_500);
    for (h, name, index) in &created {
        let f = field_of(&fields, &Lua_::LightUserData(*h)).expect("found");
        assert_eq!(&*f.name, name.as_str());
        assert_eq!(f.index, *index);
    }

    // Determinism across fresh maps & collision stepping skipping 0 on wraparound.
    let sentinel = |comp: &Arc<str>, n: &str| FieldRef {
        component: Arc::clone(comp),
        id: Some(id),
        index: 0,
        name: Arc::from(n),
        ty: Field::Bool,
        reads: true,
        writes: true,
    };
    let mut a: BTreeMap<u32, FieldRef> = BTreeMap::new();
    let mut b: BTreeMap<u32, FieldRef> = BTreeMap::new();
    // Compute the uncollided hash for ("Massive", "wrap_test", Field::Bool) first.
    let mut probe_fields = BTreeMap::new();
    let mut probe_handled = BTreeMap::new();
    let (base_h, _) = handle_of(
        (&mut probe_fields, &mut probe_handled),
        &component,
        id,
        (0, "wrap_test", Field::Bool),
        (true, true),
    );
    let base_bits = bits(base_h) as u32;
    // Occupy `base_bits` and `base_bits.wrapping_add(1)` in both maps, plus `u32::MAX` to test
    // stepping deterministically.
    for map in [&mut a, &mut b] {
        map.insert(base_bits, sentinel(&component, "occ0"));
        map.insert(base_bits.wrapping_add(1), sentinel(&component, "occ1"));
        map.insert(u32::MAX, sentinel(&component, "max"));
    }
    let (mut ha, mut hb) = (BTreeMap::new(), BTreeMap::new());
    let (h1, _) = handle_of(
        (&mut a, &mut ha),
        &component,
        id,
        (7, "wrap_test", Field::Bool),
        (true, true),
    );
    let (h2, _) = handle_of(
        (&mut b, &mut hb),
        &component,
        id,
        (7, "wrap_test", Field::Bool),
        (true, true),
    );
    assert_eq!(bits(h1), bits(h2));
    assert_ne!(bits(h1), 0);
    let mut expected = base_bits.wrapping_add(2);
    if expected == 0 {
        expected = 1;
    }
    if expected == u32::MAX {
        expected = 1;
    }
    assert_eq!(bits(h1) as u32, expected);
}

/// Multi-entity event and happening dispatch preserves exact original send/happening order across
/// both `n_rows < n_events` (indexed binary search) and `n_events <= n_rows` (direct scan)
/// regimes, and respects mid-delivery despawns.
#[test]
fn event_and_happening_index_preserves_order_in_both_regimes() {
    use crate::happenings::Happening;

    #[derive(Clone, Component)]
    struct Log {
        seq: String,
    }

    let script = "local Log = gg.component(\"Log\")\n\
                  local Tag = gg.declare(\"Tag\", { label = \"\", kill = gg.entity })\n\
                  function Tag.received(entity, name, event)\n\
                      local log = gg.each(\"Log\")[1]\n\
                      log[Log.seq] = log[Log.seq] .. entity[Tag.label] .. \":\" .. name .. \",\"\n\
                      if name == \"boom\" and gg.alive(entity[Tag.kill]) then\n\
                          gg.despawn(entity[Tag.kill])\n\
                      end\n\
                  end\n\
                  function Tag.crafted(entity)\n\
                      local log = gg.each(\"Log\")[1]\n\
                      log[Log.seq] = log[Log.seq] .. entity[Tag.label] .. \":c,\"\n\
                  end\n\
                  function Tag.arrived(entity, kind)\n\
                      local log = gg.each(\"Log\")[1]\n\
                      log[Log.seq] = log[Log.seq] .. entity[Tag.label] .. \":a\" .. kind .. \",\"\n\
                  end\n\
                  function Tag.job_done(entity, worker)\n\
                      local log = gg.each(\"Log\")[1]\n\
                      log[Log.seq] = log[Log.seq] .. entity[Tag.label] .. \":j,\"\n\
                  end\n\
                  return Tag";

    let mut world = World::default();
    world.register::<Log>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    host.load(&mut world, "scripts/tag.luau", script.to_owned())
        .expect("loads");
    let log = world.spawn(Log { seq: String::new() });
    let noise = world.spawn(());
    let worker = world.spawn(());

    let spawn_tag = |world: &mut World, label: &str| {
        let e = world.spawn(());
        world.add_default(e, "Tag").expect("added");
        world
            .set_field(e, "Tag", "label", &Value::String(label.to_owned()))
            .expect("label");
        e
    };
    let a = spawn_tag(&mut world, "A");
    let b = spawn_tag(&mut world, "B");
    let c = spawn_tag(&mut world, "C");
    // Prime `added` / `start` and enable happenings.
    host.run(&mut world);

    // Regime 1: `n_rows (3) < n_events (20)` and `n_rows (3) < n_happenings (20)`.
    // Include mid-delivery despawn of `c` when `a` receives `"boom"`.
    world
        .set_field(
            a,
            "Tag",
            "kill",
            &Value::Option(Some(Box::new(Value::Entity(c)))),
        )
        .expect("kill");
    let empty = || Value::Struct(Vec::new());
    for (target, name) in [
        (noise, "n0"),
        (b, "e1"),
        (a, "e2"),
        (c, "e3"),
        (noise, "n1"),
        (a, "boom"),
        (c, "dead_should_skip"),
        (b, "e4"),
        (a, "e5"),
    ] {
        world.send_value(target, name, empty()).expect("sent");
    }
    for i in 0..12 {
        world
            .send_value(noise, &format!("pad{i}"), empty())
            .expect("pad");
    }
    world.turn_events();

    for h in [
        Happening::Crafted { machine: noise },
        Happening::Crafted { machine: b },
        Happening::Arrived { line: a, kind: 7 },
        Happening::JobDone { job: b, worker },
        Happening::Crafted { machine: a },
    ] {
        world.happened(h);
    }
    for _ in 0..16 {
        world.happened(Happening::Crafted { machine: noise });
    }
    world.turn_happenings();

    host.run(&mut world);
    assert_eq!(
        world.get::<Log>(log).expect("log").seq,
        "B:e1,A:e2,C:e3,A:boom,B:e4,A:e5,B:c,A:a7,B:j,A:c,"
    );

    // Regime 2: `n_events (4) <= n_rows (12)` and `n_happenings (3) <= n_rows (12)`.
    world.turn_events();
    world.turn_happenings();
    world.get_mut::<Log>(log).expect("log").seq.clear();
    for i in 0..10 {
        spawn_tag(&mut world, &format!("X{i}"));
    }
    host.run(&mut world);
    for (target, name) in [(b, "r1"), (a, "r2"), (noise, "n"), (b, "r3")] {
        world.send_value(target, name, empty()).expect("sent");
    }
    world.turn_events();
    for h in [
        Happening::Arrived { line: b, kind: 3 },
        Happening::Crafted { machine: a },
        Happening::JobDone { job: a, worker },
    ] {
        world.happened(h);
    }
    world.turn_happenings();

    host.run(&mut world);
    assert_eq!(
        world.get::<Log>(log).expect("log").seq,
        "B:r1,A:r2,B:r3,B:a3,A:c,A:j,"
    );
}

/// Removing `Transform` from a down-scaled `NavMeshVolume` entity or ancestor charges the baked
/// navmesh column growth against the mod's world room and restores the `Transform` when full.
#[test]
fn removing_transform_charges_navmesh_room_and_reverts_when_full() {
    use crate::{NavMeshVolume, NavMeshVolume2D, Transform};

    let mut world = World::default();
    world
        .register_all::<(Transform, NavMeshVolume, NavMeshVolume2D)>()
        .expect("described");
    let mut host =
        Host::new(Some((Held::new("nav".to_owned(), Grant::all()), 1 << 26))).expect("Luau starts");
    // 16 MiB room: fits down-scaled volumes (~8 KiB), refuses unscaled 512x8x512 (64 MiB).
    host.shared.room.limit(16 << 20);

    // Direct entity: spawn down-scaled 512x8x512 volume, then try removing its Transform.
    let spawn_direct = "return gg.spawn({\n\
        Transform = { scale = vector.create(0.01, 0.01, 0.01) },\n\
        NavMeshVolume = { size = vector.create(512, 8, 512) },\n\
    })";
    let direct: mlua::LightUserData =
        called(&mut host, &mut world, spawn_direct, ()).expect("down-scaled fits");
    let direct_entity = Entity::from_bits(direct.0 as usize as u64).expect("entity");
    let remove = "local e = ...\ngg.remove(e, \"Transform\")";
    let ran = called::<()>(&mut host, &mut world, remove, direct);
    assert_eq!(code_of(&ran), Some("script.world_full"));
    assert_eq!(
        world
            .get::<Transform>(direct_entity)
            .expect("restored")
            .scale,
        Vec3::splat(0.01)
    );

    // Parent/child: down-scaled parent holding a 512x8x512 child volume.
    host.shared.room.start();
    let parent = world.spawn(Transform::IDENTITY.with_scale(Vec3::splat(0.01)));
    let spawn_child = "local parent = ...\n\
        return gg.spawn({\n\
            Transform = {},\n\
            NavMeshVolume = { size = vector.create(512, 8, 512) },\n\
        }, { parent = parent })";
    let _child: mlua::LightUserData =
        called(&mut host, &mut world, spawn_child, of(parent)).expect("child under scaled parent");
    let ran = called::<()>(&mut host, &mut world, remove, of(parent));
    assert_eq!(code_of(&ran), Some("script.world_full"));
    assert_eq!(
        world
            .get::<Transform>(parent)
            .expect("parent restored")
            .scale,
        Vec3::splat(0.01)
    );

    // 2D volume on a down-scaled entity also charges and restores.
    host.shared.room.start();
    let spawn_2d = "return gg.spawn({\n\
        Transform = { scale = vector.create(0.01, 0.01, 1) },\n\
        NavMeshVolume2D = { size = vector.create(512, 512, 0) },\n\
    })";
    let vol_2d: mlua::LightUserData =
        called(&mut host, &mut world, spawn_2d, ()).expect("2d down-scaled fits");
    let vol_2d_entity = Entity::from_bits(vol_2d.0 as usize as u64).expect("entity");
    let ran = called::<()>(&mut host, &mut world, remove, vol_2d);
    assert_eq!(code_of(&ran), Some("script.world_full"));
    assert_eq!(
        world
            .get::<Transform>(vol_2d_entity)
            .expect("2d restored")
            .scale,
        Vec3::new(0.01, 0.01, 1.0)
    );

    // With room for the unscaled volume, removing Transform succeeds.
    host.shared.room.limit(128 << 20);
    host.shared.room.start();
    called::<()>(&mut host, &mut world, remove, direct).expect("fits with 128 MiB room");
    assert!(world.get::<Transform>(direct_entity).is_none());
}

/// When every script uses the linear-scan branch (`n_rows >= n_events` and `n_rows >= n_happenings`),
/// `Host::run` neither sorts `event_order`/`happening_order` nor reserves `entities`, while still
/// lazily building the index if an earlier script drops a later script's row count mid-pass.
#[test]
fn linear_scan_skips_index_sorting_and_entity_reservation() {
    use crate::happenings::Happening;

    #[derive(Clone, Component)]
    struct Log {
        seq: String,
    }

    let killer = "local AA = gg.declare(\"AA\", { drop = false })\n\
                  local ZZ = gg.component(\"ZZ\")\n\
                  function AA.tick(entity)\n\
                      if not entity[AA.drop] then return end\n\
                      entity[AA.drop] = false\n\
                      for _, target in ipairs(gg.each(\"ZZ\")) do\n\
                          local label = target[ZZ.label]\n\
                          if label ~= \"Z0\" and label ~= \"Z1\" then\n\
                              gg.despawn(target)\n\
                          end\n\
                      end\n\
                  end\n\
                  return AA";
    let receiver = "local ZZ = gg.declare(\"ZZ\", { label = \"\" })\n\
                    local Log = gg.component(\"Log\")\n\
                    function ZZ.received(entity, name)\n\
                        local log = gg.each(\"Log\")[1]\n\
                        log[Log.seq] = log[Log.seq] .. entity[ZZ.label] .. \":\" .. name .. \",\"\n\
                    end\n\
                    function ZZ.crafted(entity)\n\
                        local log = gg.each(\"Log\")[1]\n\
                        log[Log.seq] = log[Log.seq] .. entity[ZZ.label] .. \":c,\"\n\
                    end\n\
                    return ZZ";

    let mut world = World::default();
    world.register::<Log>().expect("described");
    let mut host = Host::new(None).expect("Luau starts");
    host.load(&mut world, "scripts/zz.luau", receiver.to_owned())
        .expect("loads ZZ");
    host.load(&mut world, "scripts/aa.luau", killer.to_owned())
        .expect("loads AA");

    let log = world.spawn(Log { seq: String::new() });
    let aa = world.spawn(());
    world.add_default(aa, "AA").expect("AA");

    let mut zs = Vec::new();
    for i in 0..5 {
        let e = world.spawn(());
        world.add_default(e, "ZZ").expect("ZZ");
        world
            .set_field(e, "ZZ", "label", &Value::String(format!("Z{i}")))
            .expect("label");
        zs.push(e);
    }
    // Prime scripts and enable happenings.
    host.run(&mut world);
    assert_eq!(host.entities.capacity(), 0);
    assert_eq!(host.event_order.capacity(), 0);
    assert_eq!(host.happening_order.capacity(), 0);
    assert_eq!(host.matched.capacity(), 0);

    // Linear-scan regime: 3 events and 2 happenings vs 5 ZZ rows -> zero index sorting/reservation.
    let empty = || Value::Struct(Vec::new());
    world.send_value(zs[1], "e1", empty()).expect("sent");
    world.send_value(zs[0], "e2", empty()).expect("sent");
    world.send_value(zs[2], "e3", empty()).expect("sent");
    world.turn_events();
    world.happened(Happening::Crafted { machine: zs[0] });
    world.happened(Happening::Crafted { machine: zs[1] });
    world.turn_happenings();

    host.run(&mut world);
    assert_eq!(
        world.get::<Log>(log).expect("log").seq,
        "Z1:e1,Z0:e2,Z2:e3,Z0:c,Z1:c,"
    );
    assert_eq!(
        host.entities.capacity(),
        0,
        "linear scan must not reserve entities"
    );
    assert_eq!(
        host.event_order.capacity(),
        0,
        "linear scan must not sort event_order"
    );
    assert_eq!(
        host.happening_order.capacity(),
        0,
        "linear scan must not sort happening_order"
    );
    assert_eq!(
        host.matched.capacity(),
        0,
        "linear scan must not reserve matched"
    );

    // Mid-pass transition: start tick with 5 ZZ rows >= 4 events, AA despawns 3 ZZ rows -> 2 < 4,
    // triggering lazy `event_order` construction and accurate delivery to the 2 survivors.
    world.get_mut::<Log>(log).expect("log").seq.clear();
    world
        .set_field(aa, "AA", "drop", &Value::Bool(true))
        .expect("arm AA");
    let noise = world.spawn(());
    world.send_value(noise, "n0", empty()).expect("sent");
    world.send_value(zs[1], "m1", empty()).expect("sent");
    world.send_value(noise, "n1", empty()).expect("sent");
    world.send_value(zs[0], "m2", empty()).expect("sent");
    world.turn_events();
    world.turn_happenings();

    host.run(&mut world);
    assert_eq!(world.get::<Log>(log).expect("log").seq, "Z1:m1,Z0:m2,");
    assert!(
        !host.event_order.is_empty(),
        "lazy fallback built event_order after mid-pass shrink"
    );
}

/// Row 224: rehashing a full hash table owes for every live key put into the table again, so
/// writing nils to new keys of a 4,095-key table pays proportionally and fails past budget.
#[test]
fn rehashing_a_full_hash_table_pays_for_reinserted_keys() {
    let setup = "local t = {}\nfor i = 1, 4095 do t[\"k\" .. i] = true end";
    let paid = paid_beside(
        setup,
        "",
        "for i = 1, 10 do t[-i] = nil end",
        "for i = 1, 10 do end",
    );
    assert!(
        paid >= 10 * 4095,
        "10 full rehashes of 4,095 keys must pay for reinserted nodes, paid {paid}"
    );
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let script = format!("{setup}\nfor i = 1, 1000 do t[-i] = nil end");
    let ran = called::<()>(&mut host, &mut world, &script, ());
    assert!(over(&ran), "{ran:?}");
}

/// Row 225: `table.move` growing its destination's array charges for destination room plus growth
/// before resizing and settles re-inserted hash nodes, stopping runaway growth early.
#[test]
fn table_move_growing_destination_array_pays_for_room_and_hash_rebuild() {
    // Non-nil elements keep `dst`'s 1024-slot array part across hash growth, so moving to index
    // 1025 triggers `luaH_resizearray` while moving to index 1 does not.
    let setup = "local src, dst = { 1 }, table.create(1024, 1)\n\
                 for i = 1, 4095 do dst[\"k\" .. i] = true end";
    let paid = paid_beside(
        setup,
        "",
        "table.move(src, 1, 1, 1025, dst)",
        "table.move(src, 1, 1, 1, dst)",
    );
    // Room (1024 + 4096 + 1) / 4 = 1280 plus 4095 re-inserted hash keys.
    assert!(
        paid >= 1280 + 4095,
        "growing destination with 4,095 hash keys must charge room + re-insertions, paid {paid}"
    );

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let loop_grow = "local src, dst = { 1 }, {}\n\
                     for i = 1, 4095 do dst[\"k\" .. i] = true end\n\
                     for k = 1, 1000 do table.move(src, 1, 1, k, dst) end";
    let ran = called::<()>(&mut host, &mut world, loop_grow, ());
    assert!(over(&ran), "{ran:?}");

    // Pure-array repeated growth (`t - 1 == sizearray`) charges `gg_room(dst) + growth` before
    // resizing, exhausting budget quickly rather than reallocating a huge array for free.
    let mut host = Host::new(None).expect("Luau starts");
    let array_grow = "local src, dst = { 1 }, table.create(65536, 1)\n\
                      for k = 65537, 65700 do table.move(src, 1, 1, k, dst) end";
    let ran = called::<()>(&mut host, &mut world, array_grow, ());
    assert!(
        over(&ran),
        "repeated pure-array tmove growth must fail budget: {ran:?}"
    );
}

/// Row 228: tile-world calls charge deterministically for building `TerrainGen` makers against a
/// per-pass 8-entry LRU cache (never inspecting process-global `KEPT`/`MODELS`), across all call
/// sites (`tile`, `tile_seen`, `fits`, `set_tile`, `carve`, `field_at`, `room_field`, `room_at`).
#[test]
fn terrain_gen_maker_build_charges_deterministically_across_calls() {
    use crate::{PathGrid, TerrainGen, Tile, TileFields, TileWorld, Transform};

    // 1. Seed mutation charges every call across all single-world tile calls.
    for (name, call) in [
        ("tile", "local t = gg.tile(at)"),
        ("tile_seen", "local x, y = gg.tile_seen(at)"),
        ("fits", "local f = gg.fits(at, 1, 1)"),
        ("set_tile", "gg.set_tile(at, \"x\")"),
        ("field_at", "local t = gg.field_at(\"temperature\", at)"),
        ("room_field", "local m = gg.room_field(\"temperature\", at)"),
        ("room_field_gas", "local m = gg.room_field(\"gas\", at)"),
        ("room_at", "local r = gg.room_at(at)"),
    ] {
        let mut world = World::default();
        let tiles = TileWorld {
            cliffs: Some(Tile::new('^', 0)),
            ..TileWorld::default()
        };
        let entity = world.spawn((
            Transform::IDENTITY,
            tiles,
            TerrainGen::default(),
            TileFields::default(),
            PathGrid::default(),
        ));
        let mut host = Host::new(None).expect("Luau starts");
        let script = format!(
            "local e, T = ..., gg.component(\"TerrainGen\")\n\
             local at = vector.create(0.5, -0.5, 0)\n\
             for s = 1, 100 do e[T.seed] = s {call} end"
        );
        let ran = called::<()>(&mut host, &mut world, &script, of(entity));
        assert!(
            over(&ran),
            "{name}: seed churn should exhaust budget: {ran:?}"
        );
    }

    // 2. Per-pass 8-entry LRU: 8 distinct worlds cache after first carve, 9 distinct worlds
    // thrash every carve even though process-global KEPT holds 32.
    let spend_carve = |n_worlds: usize, calls: usize| {
        let mut world = World::default();
        for i in 0..n_worlds {
            let mut terrain = TerrainGen {
                seed: i as u64 + 1,
                ..TerrainGen::default()
            };
            // A 6x6 site (~128 patterns -> ~4,096 interrupts/maker) keeps 8 worlds well within one
            // budget on the first carve while 9 worlds thrash past budget over repeated carves.
            terrain.sites[0].example = vec!["??????".into(); 6];
            world.spawn((Transform::IDENTITY, TileWorld::default(), terrain));
        }
        let mut host = Host::new(None).expect("Luau starts");
        let script = format!(
            "local at = vector.create(0.5, -0.5, 0)\n\
             for _ = 1, {calls} do gg.carve(at, 0.2) end"
        );
        let ran = called::<()>(&mut host, &mut world, &script, ());
        let left = host.shared.budget.get();
        (ran, BUDGET - left)
    };
    let (ran_8_once, paid_8_once) = spend_carve(8, 1);
    assert!(ran_8_once.is_ok(), "{ran_8_once:?}");
    let (ran_8_twice, paid_8_twice) = spend_carve(8, 2);
    assert!(ran_8_twice.is_ok(), "{ran_8_twice:?}");
    let second_carve_delta = paid_8_twice - paid_8_once;
    assert!(
        second_carve_delta * 4 < paid_8_once,
        "8 worlds should hit per-pass LRU on 2nd carve: once={paid_8_once}, twice={paid_8_twice}"
    );
    // 9 worlds thrash the 8-entry per-pass LRU -> 40 carves exhaust 1M budget.
    let (ran_9, _) = spend_carve(9, 40);
    assert!(
        over(&ran_9),
        "9 distinct worlds must thrash 8-entry per-pass LRU: {ran_9:?}"
    );

    // 3. Clearing cache between passes: a second pass charges again.
    let mut world = World::default();
    world.spawn((
        Transform::IDENTITY,
        TileWorld::default(),
        TerrainGen::default(),
    ));
    let mut host = Host::new(None).expect("Luau starts");
    let script = "local at = vector.create(0.5, -0.5, 0) local t = gg.tile(at)";
    called::<()>(&mut host, &mut world, script, ()).expect("pass 1");
    let pass1 = BUDGET - host.shared.budget.get();
    called::<()>(&mut host, &mut world, script, ()).expect("pass 2");
    let pass2 = BUDGET - host.shared.budget.get();
    assert_eq!(
        pass1, pass2,
        "each pass charges identically regardless of global cache"
    );
}

/// Row 230: writing any `TileGen` or `TerrainGen` field on an entity with `TileMap` charges for
/// the refill it triggers and reverts the write on budget exhaustion.
#[test]
fn writing_generator_fields_on_tile_map_charges_for_refill_and_reverts() {
    use crate::{TerrainGen, TileGen, TileMap, TileWorld};

    // 1. TileGen numeric (`seed`) and string (`stone`) writes on a huge TileMap exhaust budget and
    // revert the field so `needs_fill` remains false.
    let mut world = World::default();
    let mut tg = TileGen {
        width: 1024,
        height: 1024,
        seed: 7,
        ..TileGen::default()
    };
    tg.made = tg.digest();
    let map = TileMap {
        tiles: vec![".".to_owned()],
        ..TileMap::default()
    };
    let entity = world.spawn((map, tg));
    let mut host = Host::new(None).expect("Luau starts");

    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TileGen\") e[G.seed] = 8",
        of(entity),
    );
    assert!(
        over(&ran),
        "large TileGen seed write must fail budget: {ran:?}"
    );
    assert_eq!(
        world.get::<TileGen>(entity).expect("tg").seed,
        7,
        "seed must revert on budget exhaustion"
    );

    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TileGen\") e[G.stone] = \"X\"",
        of(entity),
    );
    assert!(
        over(&ran),
        "large TileGen string write must fail budget: {ran:?}"
    );
    assert_eq!(
        world.get::<TileGen>(entity).expect("tg").stone,
        "#",
        "string field must revert on budget exhaustion"
    );

    // Writing the same seed (needs_fill == false) succeeds with no refill charge.
    called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TileGen\") e[G.seed] = 7",
        of(entity),
    )
    .expect("no-op write pays no refill");

    // 2. Small TileGen write succeeds and pays `tile_gen_fill(32 * 32)`.
    let mut small = TileGen {
        width: 32,
        height: 32,
        seed: 1,
        ..TileGen::default()
    };
    small.made = small.digest();
    let small_e = world.spawn((
        TileMap {
            tiles: vec![".".to_owned()],
            ..TileMap::default()
        },
        small,
    ));
    let mut host = Host::new(None).expect("Luau starts");
    let paid_noop = {
        called::<()>(
            &mut host,
            &mut world,
            "local e, G = ..., gg.component(\"TileGen\") e[G.seed] = 1",
            of(small_e),
        )
        .expect("noop");
        BUDGET - host.shared.budget.get()
    };
    let paid_change = {
        called::<()>(
            &mut host,
            &mut world,
            "local e, G = ..., gg.component(\"TileGen\") e[G.seed] = 2",
            of(small_e),
        )
        .expect("change");
        BUDGET - host.shared.budget.get()
    };
    // It pays for reading the tile the map holds too.
    assert_eq!(
        u64::from(paid_change - paid_noop),
        hooks::tile_gen_fill(32 * 32) + hooks::tiles_read(8 + 1)
    );

    // 3. TerrainGen numeric (`seed`) and string (`river`) writes on a large TileMap fail and revert.
    let mut terr = TerrainGen {
        width: 512,
        height: 512,
        seed: 3,
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    terr.made = terr.digest();
    let terr_e = world.spawn((
        TileMap {
            tiles: vec![".".to_owned()],
            ..TileMap::default()
        },
        terr,
    ));
    let mut host = Host::new(None).expect("Luau starts");
    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TerrainGen\") e[G.seed] = 4",
        of(terr_e),
    );
    assert!(
        over(&ran),
        "large TerrainGen seed write must fail budget: {ran:?}"
    );
    assert_eq!(world.get::<TerrainGen>(terr_e).expect("terr").seed, 3);

    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TerrainGen\") e[G.river] = \"R\"",
        of(terr_e),
    );
    assert!(
        over(&ran),
        "large TerrainGen river write must fail budget: {ran:?}"
    );
    assert_eq!(world.get::<TerrainGen>(terr_e).expect("terr").river, "w");

    // 4. TerrainGen with huge string still pays `digested` even on a no-op write.
    let mut huge_str = TerrainGen {
        width: 4,
        height: 4,
        seed: 5,
        ramps_on: "x".repeat(1 << 20),
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    huge_str.made = huge_str.digest();
    let huge_e = world.spawn((
        TileMap {
            tiles: vec![".".to_owned()],
            ..TileMap::default()
        },
        huge_str,
    ));
    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TerrainGen\") e[G.seed] = 5",
        of(huge_e),
    );
    assert!(
        over(&ran),
        "no-op write on 1 MiB TerrainGen must still pay digested: {ran:?}"
    );

    // 5. Game script (GAME_BUDGET) writing a 4096x4096 TerrainGen on TileMap fails and reverts.
    let mut giant = TerrainGen {
        width: 4096,
        height: 4096,
        seed: 9,
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    giant.made = giant.digest();
    let giant_e = world.spawn((
        TileMap {
            tiles: vec![".".to_owned()],
            ..TileMap::default()
        },
        giant,
    ));
    let ran = called_within::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TerrainGen\") e[G.seed] = 10",
        of(giant_e),
        GAME_BUDGET,
    );
    assert!(
        over(&ran),
        "4096x4096 TerrainGen write must exceed GAME_BUDGET and revert: {ran:?}"
    );
    assert_eq!(world.get::<TerrainGen>(giant_e).expect("giant").seed, 9);

    // 6. TileWorld (no TileMap) does not trigger TileMap refill charge on seed write.
    let tw_e = world.spawn((
        TileWorld::default(),
        TerrainGen {
            width: 4096,
            height: 4096,
            seed: 1,
            sites: Vec::new(),
            ..TerrainGen::default()
        },
    ));
    called::<()>(
        &mut host,
        &mut world,
        "local e, G = ..., gg.component(\"TerrainGen\") e[G.seed] = 2",
        of(tw_e),
    )
    .expect("TileWorld without TileMap pays no TileMap refill");
    assert_eq!(world.get::<TerrainGen>(tw_e).expect("tw").seed, 2);
}

/// Row 245: after one game-script call exhausts its budget in a pass, later calls in the same pass
/// clamp to `BUDGET` (and report `1000000` in budget errors), resetting on the next pass; temporary
/// `take`/`refund` calls (like `string.unpack`) never trip the cap.
#[test]
fn runaway_game_script_caps_remaining_calls_in_pass_to_mod_budget() {
    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");

    // Script AA runs first (alphabetical): when `runaway` is true it exhausts GAME_BUDGET by work
    // cost (string.rep); when `unpack` is true it exercises `take`/`refund` without exhausting.
    let script_a = "local AA = gg.declare(\"AA\", { runaway = false, unpack = false, done = 0 })\n\
                    function AA.tick(e, dt)\n\
                        if e[AA.runaway] then\n\
                            for _ = 1, 2000 do local s = string.rep(\"x\", 1048576) end\n\
                        elseif e[AA.unpack] then\n\
                            local d = string.pack(\"s4\", \"hi\")\n\
                            local v = string.unpack(\"s4\", d)\n\
                        end\n\
                        e[AA.done] = e[AA.done] + 1\n\
                    end\n\
                    return AA";
    // Script BB runs second: each tick does ~2,000,000 interrupts of work (> BUDGET 1M, << 64M).
    let script_b = "local BB = gg.declare(\"BB\", { done = 0 })\n\
                    function BB.tick(e, dt)\n\
                        for _ = 1, 32 do local s = string.rep(\"x\", 1048576) end\n\
                        e[BB.done] = e[BB.done] + 1\n\
                    end\n\
                    return BB";
    host.load(&mut world, "scripts/aa.luau", script_a.to_owned())
        .expect("loads AA");
    host.load(&mut world, "scripts/bb.luau", script_b.to_owned())
        .expect("loads BB");

    let ea = world.spawn(());
    world.add_default(ea, "AA").expect("AA");
    let eb = world.spawn(());
    world.add_default(eb, "BB").expect("BB");

    // Pass 1: AA does `string.unpack` (`take`/`refund`), must NOT cap BB (2M interrupts succeeds).
    world
        .set_field(ea, "AA", "unpack", &Value::Bool(true))
        .expect("set");
    host.run(&mut world);
    assert_eq!(
        world.get_field(ea, "AA", "done").expect("a"),
        Value::F64(1.0)
    );
    assert_eq!(
        world.get_field(eb, "BB", "done").expect("b"),
        Value::F64(1.0)
    );

    // Pass 2: AA runs away and exhausts GAME_BUDGET -> BB in the SAME pass is clamped to BUDGET
    // (1,000,000) and fails.
    world
        .set_field(ea, "AA", "runaway", &Value::Bool(true))
        .expect("set");
    let logged = crate::testing::logged();
    host.run(&mut world);
    let logged_codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(logged_codes, ["script.error", "script.error"]);
    assert_eq!(
        world.get_field(eb, "BB", "done").expect("b"),
        Value::F64(1.0)
    );

    // Pass 3: disable AA's runaway -> `lent()` resets `capped`, so BB gets full GAME_BUDGET again.
    world
        .set_field(ea, "AA", "runaway", &Value::Bool(false))
        .expect("set");
    host.run(&mut world);
    assert_eq!(
        world.get_field(eb, "BB", "done").expect("b"),
        Value::F64(2.0),
        "next pass must restore GAME_BUDGET"
    );

    // Verify exact reported budget numbers (`64000000` on first exhaustion, `1000000` on capped
    // follow-up call in the same pass, and `64000000` restored in the next pass).
    let Host { lua, shared, .. } = &mut host;
    let (err1, err2) = super::host::lent(shared, &mut world, || {
        super::host::calling(shared);
        let e1 = lua
            .load("for _ = 1, 2000 do local s = string.rep(\"x\", 1048576) end")
            .exec()
            .expect_err("first call exhausts GAME_BUDGET")
            .to_string();
        super::host::calling(shared);
        let e2 = lua
            .load("for _ = 1, 32 do local s = string.rep(\"x\", 1048576) end")
            .exec()
            .expect_err("second call in same pass clamped to BUDGET")
            .to_string();
        (e1, e2)
    });
    assert!(
        err1.contains(&format!("budget of {GAME_BUDGET}")),
        "first call must report GAME_BUDGET: {err1}"
    );
    assert!(
        err2.contains(&format!("budget of {BUDGET}")),
        "capped follow-up must report BUDGET: {err2}"
    );
    super::host::lent(shared, &mut world, || {
        super::host::calling(shared);
        lua.load("for _ = 1, 32 do local s = string.rep(\"x\", 1048576) end")
            .exec()
            .expect("next pass restores GAME_BUDGET");
    });
}

/// Row 230: `gg.spawn` and `gg.add` charge for `TileGen`/`TerrainGen` refills on `TileMap`
/// entities (and revert cleanly on budget exhaustion), while `script.world_full` still wins when
/// out of room.
#[test]
fn spawn_and_add_on_tile_map_charge_for_refill_and_revert() {
    use crate::{TerrainGen, TileGen, TileMap};

    let mut world = World::default();
    world
        .register_all::<(TileMap, TileGen, TerrainGen)>()
        .expect("registered");

    let mut host = Host::new(None).expect("Luau starts");

    // 1. Removing and re-adding a huge TerrainGen onto an existing TileMap is charged and reverts.
    let mut terr = TerrainGen {
        width: 8,
        height: 8,
        seed: 1,
        sites: Vec::new(),
        ..TerrainGen::default()
    };
    terr.made = terr.digest();
    let entity = world.spawn((
        TileMap {
            tiles: vec![".".to_owned()],
            ..TileMap::default()
        },
        terr,
    ));
    let ran = called::<()>(
        &mut host,
        &mut world,
        "local e = ...\n\
         gg.remove(e, \"TerrainGen\")\n\
         gg.add(e, \"TerrainGen\", { width = 4096, height = 4096, seed = 2 })",
        of(entity),
    );
    assert!(
        over(&ran),
        "remove+add of 4096x4096 TerrainGen must exhaust budget: {ran:?}"
    );
    assert!(
        world.get::<TerrainGen>(entity).is_none(),
        "failed gg.add must revert TerrainGen cleanly"
    );

    // 2. Spawning `{ TileMap = {}, TerrainGen = { width = 4096, height = 4096 } }` or
    // `{ TileMap = {}, TileGen = { width = 4096, height = 4096 } }` is charged and despawns.
    let before = world.entities(None).expect("entities").count();
    for script in [
        "gg.spawn({ TileMap = {}, TerrainGen = { width = 4096, height = 4096 } })",
        "gg.spawn({ TileMap = {}, TileGen = { width = 4096, height = 4096 } })",
    ] {
        let ran = called::<()>(&mut host, &mut world, script, ());
        assert!(over(&ran), "{script}: must exhaust budget: {ran:?}");
        assert_eq!(
            world.entities(None).expect("entities").count(),
            before,
            "{script}: failed gg.spawn must despawn entity cleanly"
        );
    }

    // 3. Adding `TileMap` onto an entity that already holds a huge `TerrainGen` or `TileGen` is
    // charged and reverts cleanly.
    let lone_terrain = world.spawn(TerrainGen {
        width: 4096,
        height: 4096,
        seed: 3,
        sites: Vec::new(),
        ..TerrainGen::default()
    });
    let lone_tile = world.spawn(TileGen {
        width: 4096,
        height: 4096,
        seed: 4,
        ..TileGen::default()
    });
    for target in [lone_terrain, lone_tile] {
        let ran = called::<()>(
            &mut host,
            &mut world,
            "local e = ... gg.add(e, \"TileMap\", {})",
            of(target),
        );
        assert!(
            over(&ran),
            "gg.add TileMap onto huge generator must exhaust budget: {ran:?}"
        );
        assert!(
            world.get::<TileMap>(target).is_none(),
            "failed gg.add TileMap must revert cleanly"
        );
    }

    // 4. Out-of-room mod still fails with `script.world_full` before refill charge.
    let grant = crate::grant::Grant::parse(["write:TileMap", "write:TileGen"]).expect("grant");
    let held = Held::new("tight".to_owned(), grant);
    let mut mod_host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
    mod_host.shared.room.limit(1);
    let before = world.entities(None).expect("entities").count();
    let ran = called::<()>(
        &mut mod_host,
        &mut world,
        "gg.spawn({ TileMap = {}, TileGen = { width = 4096, height = 4096 } })",
        (),
    );
    assert_eq!(code_of(&ran), Some("script.world_full"), "{ran:?}");
    assert_eq!(world.entities(None).expect("entities").count(), before);
}

/// `LOP_SETLIST` resizing a table literal with hash keys and a trailing multi-return settles its
/// reinsertion charge immediately before straight-line code continues.
#[test]
fn setlist_table_literal_settles_hash_reinsertion_immediately() {
    let keys: String = (1..=512).map(|i| format!("k{i} = {i}, ")).collect();
    let base_script = format!(
        "local out = ...\n\
         local function tail() return 1, 2 end\n\
         local t = {{ {keys} }}\n\
         out.reached = true"
    );
    let setlist_script = format!(
        "local out = ...\n\
         local function tail() return 1, 2 end\n\
         local t = {{ {keys}tail() }}\n\
         out.reached = true"
    );

    let mut world = World::default();
    let mut host = Host::new(None).expect("Luau starts");
    let out_base = host.lua.create_table().expect("table");
    called::<()>(&mut host, &mut world, &base_script, out_base.clone()).expect("base fits");
    let paid_base = BUDGET - host.shared.budget.get();
    assert!(out_base.get::<bool>("reached").expect("reached"));

    let out_full = host.lua.create_table().expect("table");
    called::<()>(&mut host, &mut world, &setlist_script, out_full.clone()).expect("full fits");
    let paid_full = BUDGET - host.shared.budget.get();
    assert!(out_full.get::<bool>("reached").expect("reached"));
    // 512 hash keys reinserted at GG_REINSERTED_INTERRUPTS (4) = 2,048 interrupts.
    assert!(
        paid_full.saturating_sub(paid_base) >= 512 * 4,
        "LOP_SETLIST must pay for reinserted hash keys: base={paid_base}, full={paid_full}"
    );

    // Budget comfortably builds the hash keys and returns from `tail()`, but falls short of the
    // 2,048-interrupt reinsertion owed inside `luaH_resizearray`. Immediate `gg_settle` must fail
    // at `LOP_SETLIST` before the straight-line `out.reached = true` runs.
    let tight = paid_base + 512;
    assert!(tight < paid_full, "tight={tight}, paid_full={paid_full}");
    let out_tight = host.lua.create_table().expect("table");
    out_tight.set("reached", false).expect("set");
    let ran = called_within::<()>(
        &mut host,
        &mut world,
        &setlist_script,
        out_tight.clone(),
        tight,
    );
    assert!(over(&ran), "tight budget must fail at LOP_SETLIST: {ran:?}");
    assert!(
        !out_tight.get::<bool>("reached").expect("reached"),
        "straight-line write after LOP_SETLIST must not execute after budget exhaustion"
    );
}

/// `gg.room_at` returns a 3rd value (`roofed`) indicating whether the tile's enclosing room sits
/// under a `TileWorld` with `room_roof: Some(...)`, `false` for unroofed rooms (`room_roof: None`
/// or `TileMap`), and `nil` outdoors or on a door.
#[test]
fn room_at_reports_whether_room_is_roofed() {
    use crate::{PathGrid, RoomRoof, Tile, TileGen, TileMap, TileWorld, Transform};

    let mut world = World::default();
    let mut tiles = TileWorld {
        legend: vec![
            Tile::new('#', 0).solid(),
            Tile::new('+', 1),
            Tile::new('R', 2),
        ]
        .into(),
        room_roof: Some(RoomRoof::new('R')),
        ..TileWorld::default()
    };
    for (x, y) in (0..=3).flat_map(|x| (0..=3).map(move |y| (x, y))) {
        if x == 0 || x == 3 || y == 0 || y == 3 {
            let wall = if [x, y] == [3, 1] { '+' } else { '#' };
            tiles.set(None::<&TileGen>, [x, y], wall);
        }
    }
    let grid = PathGrid {
        doors: "+".into(),
        ..PathGrid::default()
    };
    let entity = world.spawn((Transform::IDENTITY, tiles, grid.clone()));
    let mut host = Host::new(None).expect("Luau starts");

    let ask = "local x, y = ... return gg.room_at(gg.tile_middle(x, y))";
    let (name, count, roofed): (Option<String>, Option<u32>, Option<bool>) =
        called(&mut host, &mut world, ask, (1, 1)).expect("in roofed room");
    assert!(name.is_some());
    assert_eq!(count, Some(4));
    assert_eq!(roofed, Some(true));

    let (door_name, door_count, door_roofed): (Option<String>, Option<u32>, Option<bool>) =
        called(&mut host, &mut world, ask, (3, 1)).expect("on door");
    assert_eq!((door_name, door_count, door_roofed), (None, None, None));

    let (out_name, out_count, out_roofed): (Option<String>, Option<u32>, Option<bool>) =
        called(&mut host, &mut world, ask, (5, 5)).expect("outdoors");
    assert_eq!((out_name, out_count, out_roofed), (None, None, None));

    // Clearing `room_roof` flips the 3rd return value to `false`.
    world.get_mut::<TileWorld>(entity).expect("tw").room_roof = None;
    let (name, count, roofed): (Option<String>, Option<u32>, Option<bool>) =
        called(&mut host, &mut world, ask, (1, 1)).expect("in unroofed room");
    assert!(name.is_some());
    assert_eq!(count, Some(4));
    assert_eq!(roofed, Some(false));

    // A `TileMap` (no `TileWorld`) reports `roofed == false`.
    world.despawn(entity).expect("despawned");
    let map = TileMap {
        tiles: vec![
            "####".to_owned(),
            "#..+".to_owned(),
            "#..#".to_owned(),
            "####".to_owned(),
        ],
        legend: vec![Tile::new('#', 0).solid(), Tile::new('+', 1)].into(),
        ..TileMap::default()
    };
    world.spawn((Transform::IDENTITY, map, grid));
    let (name, count, roofed): (Option<String>, Option<u32>, Option<bool>) =
        called(&mut host, &mut world, ask, (1, 1)).expect("in TileMap room");
    assert!(name.is_some());
    assert_eq!(count, Some(4));
    assert_eq!(roofed, Some(false));
}
