//! Workers in a real Blender: started, called, and stopped.
//!
//! `GG_SKIP_BLENDER_TESTS` skips them, as CI's jobs set it. Without it, a missing Blender fails
//! them in CI and skips them elsewhere, saying so.

#![allow(clippy::let_underscore_must_use, reason = "tests discard freely")]

use std::time::Duration;

use gg_art::blender::Blender;
use gg_art::codes;
use gg_art::worker::{self, Script, State};
use serde_json::json;

/// A worker models a cube with a procedural material, bakes it and exports a GLB, keeps
/// Blender's data between runs, says a script's error, and stops when asked.
#[test]
#[cfg_attr(gg_skip_blender_tests, ignore = "GG_SKIP_BLENDER_TESTS is set")]
fn a_worker_makes_a_model_and_stops() {
    let test = "a_worker_makes_a_model_and_stops";
    if !gg_art::test_runs(test, "GG_SKIP_BLENDER_TESTS", Blender::find) {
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
    let fresh = dir.join("fresh.py");
    let script = "ob = bpy.data.objects.new('cube', bpy.data.meshes.new('cube'))\n\
                  result = sorted(o.name for o in bpy.data.objects)\n";
    std::fs::write(&fresh, script).expect("a recipe script");
    let clean = worker::run(
        &record,
        &Script::File(fresh),
        &json!({}),
        Some(Duration::from_secs(30)),
    );
    assert_eq!(
        clean.expect("ran")["result"],
        json!(["cube"]),
        "a file run starts from an empty scene without `.001`"
    );
    let raised = worker::run(
        &record,
        &Script::Code("raise KeyError('nope')".to_owned()),
        &json!({}),
        Some(Duration::from_secs(30)),
    );
    let raised = raised.expect_err("raised");
    assert_eq!(raised.code, codes::ART_SCRIPT.as_str());
    assert!(raised.message.contains("KeyError"), "{}", raised.message);

    worker::stop(&record).expect("stopped");
    let listed = worker::list().expect("listed");
    assert!(listed.iter().all(|(found, _)| found.port != record.port));
    let _ = std::fs::remove_dir_all(&dir);
}
