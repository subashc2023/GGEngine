//! Workers in a real Blender: started, called, and stopped.
//!
//! `GG_SKIP_BLENDER_TESTS` skips them, as CI's jobs set it. Without it, a missing Blender fails
//! them in CI and skips them elsewhere, saying so.

use std::io::Write as _;
use std::time::Duration;

use gg_art::blender::Blender;
use gg_art::worker::{self, Script, State};
use serde_json::json;

/// Whether test `test` runs: a Blender is found, and `GG_SKIP_BLENDER_TESTS` isn't set.
///
/// # Panics
///
/// - In CI (`CI` set), if no Blender is found and `GG_SKIP_BLENDER_TESTS` isn't set.
fn runs(test: &str) -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("GG_SKIP_BLENDER_TESTS") {
        println!("skipped: GG_SKIP_BLENDER_TESTS is set");
        return false;
    }
    let Err(failure) = Blender::find() else {
        return true;
    };
    let message = failure.message;
    assert!(!set("CI"), "{message}; GG_SKIP_BLENDER_TESTS skips it");
    // Past libtest's capture, which keeps a passing test's prints.
    let _ = writeln!(std::io::stderr(), "{test} skipped: {message}");
    false
}

/// A worker models a cube with a procedural material, bakes it and exports a GLB, keeps
/// Blender's data between runs, says a script's error, and stops when asked.
#[test]
fn a_worker_makes_a_model_and_stops() {
    if !runs("a_worker_makes_a_model_and_stops") {
        return;
    }
    let record = worker::start(Some("test")).expect("started");
    let listed = worker::list().expect("listed");
    let state = listed.iter().find(|(found, _)| found.port == record.port);
    assert_eq!(state.map(|(_, state)| *state), Some(State::Idle));

    let dir = std::env::temp_dir().join(format!("gg-art-test-{}", std::process::id()));
    let glb = dir.join("cube.glb");
    let code = r#"
import bmesh
mesh = bpy.data.meshes.new("cube")
ob = bpy.data.objects.new("cube", mesh)
with gg.edit(ob) as bm:
    bmesh.ops.create_cube(bm, size=1.0)
material = bpy.data.materials.new("cube_painted")
material.use_nodes = True
tree = material.node_tree
noise = tree.nodes.new("ShaderNodeTexNoise")
tree.links.new(noise.outputs["Color"], tree.nodes["Principled BSDF"].inputs["Base Color"])
mesh.materials.append(material)
cover = gg.unwrap(ob)
baked = gg.bake(ob, "cube", size=64)
gg.export_glb(ob, args["out"])
result = {"cover": cover, "normal": baked["normal"] is not None}
"#;
    let ran = worker::run(
        &record,
        &Script::Code(code.to_owned()),
        &json!({"out": glb}),
        Some(Duration::from_secs(300)),
    );
    let ran = ran.unwrap_or_else(|failure| {
        let _ = worker::stop(&record);
        panic!("{}: {}", failure.code, failure.message)
    });
    assert!(
        ran["result"]["cover"].as_f64().expect("a share") > 0.3,
        "{ran}"
    );
    assert_eq!(
        ran["result"]["normal"],
        json!(false),
        "no node drives Normal"
    );
    let bytes = std::fs::read(&glb).expect("the GLB");
    assert_eq!(&bytes[..4], b"glTF");

    let kept = worker::run(
        &record,
        &Script::Code("result = sorted(o.name for o in bpy.data.objects)".to_owned()),
        &json!({}),
        Some(Duration::from_secs(30)),
    );
    assert_eq!(kept.expect("ran")["result"], json!(["cube"]));
    let raised = worker::run(
        &record,
        &Script::Code("raise KeyError('nope')".to_owned()),
        &json!({}),
        Some(Duration::from_secs(30)),
    );
    let raised = raised.expect_err("raised");
    assert_eq!(raised.code, "art.script");
    assert!(raised.message.contains("KeyError"), "{}", raised.message);

    worker::stop(&record).expect("stopped");
    let listed = worker::list().expect("listed");
    assert!(listed.iter().all(|(found, _)| found.port != record.port));
    let _ = std::fs::remove_dir_all(&dir);
}
