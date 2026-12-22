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

/// The kit models a painted character on a rig, whose clips and colors its GLB holds, and a side
/// view's ground, piece 0 clear.
#[test]
#[cfg_attr(gg_skip_blender_tests, ignore = "GG_SKIP_BLENDER_TESTS is set")]
fn the_kit_models_rigs_and_paints() {
    let test = "the_kit_models_rigs_and_paints";
    if !gg_art::test_runs(test, "GG_SKIP_BLENDER_TESTS", Blender::find) {
        return;
    }
    let record = worker::start(Some("kit test")).expect("started");
    let dir = std::env::temp_dir().join(format!("gg-art-kit-{}", std::process::id()));
    let code = r##"
import os
body = gg.capsule((0, 0, 0.3), (0, 0, 0.7), 0.25, 0.2).blend(gg.sphere((0.2, 0, 0.5), 0.1), 0.05)
skin = gg.Paint("#f6e6c6").fade(0.2, 0.7, "#c99f98", flip=True).mottled(0.1)
body = gg.solid("body", body, skin, gg.surface("wax", roughness=0.5), step=0.03)
tail = gg.solid("tail", gg.tube([(0, 0.2, 0.3, 0.06), (0, 0.5, 0.3, 0.03)]), "#884422", step=0.02)
rig = gg.rig("hero", {
    "root": ((0, 0, 0), (0, 0, 0.3)),
    "tail": ((0, 0.2, 0.3), (0, 0.5, 0.3), "root"),
})
gg.bind(body, rig, "root")
gg.bind(tail, rig)
gg.clip(rig, "wag", 0.5, [(0, {"tail": gg.pose(turn=(0, 0, 40))}), (0.5, {"tail": gg.pose(turn=(0, 0, -40))})])
gg.clip(rig, "squash", 0.2, [(0, {}), (1, {"root": gg.pose(stretch=0.7)})], loop=False)
hero = gg.export_glb([rig, body, tail], os.path.join(args["dir"], "hero.glb"))
inside = body.data.vertices[0].co.length < 1.2
pieces = gg.ledges("hill", gg.Paint("#6d4356").mottled(0.1, 5, period=1), top="#6f9a45", step=0.05)
try:
    gg.solid("nothing", gg.sphere((0, 0, 0), 0.1) - gg.sphere((0, 0, 0), 0.2))
    empty = "made"
except ValueError as error:
    empty = str(error)
result = {"inside": inside, "pieces": [len(p) for p in pieces], "empty": empty}
"##;
    let ran = worker::run(
        &record,
        &Script::Code(code.to_owned()),
        &json!({"dir": dir}),
        Some(Duration::from_secs(300)),
    );
    let _ = worker::stop(&record);
    let ran = ran.unwrap_or_else(|failure| panic!("{}: {}", failure.code, failure.message));
    let result = &ran["result"];
    assert_eq!(result["inside"], json!(true));
    assert!(
        result["empty"].as_str().expect("said").contains("empty"),
        "{result}"
    );
    let pieces = result["pieces"].as_array().expect("pieces");
    assert_eq!(pieces.len(), 16);
    // Under a ceiling there's no grass; on flat ground there's a mat and its blades.
    assert_eq!(
        (&pieces[3], &pieces[12]),
        (&json!(1), &json!(3)),
        "{result}"
    );

    let bytes = std::fs::read(dir.join("hero.glb")).expect("the GLB");
    let length = u32::from_le_bytes(bytes[12..16].try_into().expect("four")) as usize;
    let gltf: serde_json::Value = serde_json::from_slice(&bytes[20..20 + length]).expect("JSON");
    let mut clips: Vec<_> = (gltf["animations"].as_array().expect("clips").iter())
        .map(|clip| clip["name"].as_str().expect("named"))
        .collect();
    clips.sort_unstable();
    assert_eq!(clips, ["squash", "wag"]);
    assert_eq!(
        gltf["skins"][0]["joints"].as_array().expect("joints").len(),
        2
    );
    for mesh in gltf["meshes"].as_array().expect("meshes") {
        let attributes = &mesh["primitives"][0]["attributes"];
        assert!(attributes["COLOR_0"].is_number(), "painted: {attributes}");
        assert!(attributes["JOINTS_0"].is_number(), "bound: {attributes}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
