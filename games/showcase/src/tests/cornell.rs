//! The Cornell boxes that gg-renderer's paths are held to, as the showcase's Cornell scene shows
//! them: a view of each.

use std::fs;

use gg_engine::math::{Vec3, to_radians};
use gg_engine::{
    Camera, Environment, Light, LightKind, ModelRoot, PrefabRoot, Projection, Sky, Transform, World,
};

use super::{dir, loaded};
use crate::Command;
use crate::components::{Scenery, View};
use crate::systems::apply;

/// Each box: its name, which names its model and its prefab, and its file in gg-renderer's
/// references, which its test `paths_traced_through_the_cornell_box_match_cycles` traces. In the
/// order of the scene's views.
const BOXES: [(&str, &str); 4] = [
    (
        "cornell_box",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box.txt"),
    ),
    (
        "cornell_box_lights",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_lights.txt"),
    ),
    (
        "cornell_box_metal",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_metal.txt"),
    ),
    (
        "cornell_box_plastic",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_plastic.txt"),
    ),
];

/// The showcase's Cornell scene shows the boxes gg-renderer's paths are held to, a view of each.
///
/// - Each box's model is written from its file, a node and a mesh of each material's quads, each
///   triangle flat, as the renderer's test draws them. `GG_UPDATE_REFERENCES=1` writes it again.
/// - The scene is exposed at 1 under no sky.
/// - A pick of a view puts its box in place of the last: the box's prefab alone, holding its model
///   and nothing else to see, and its lights, as its file has them. The view sees through the
///   file's camera. The test picks each view in turn, then the first again.
#[test]
fn the_cornell_scene_shows_the_renderers_boxes() {
    let update = std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1");
    let boxes = BOXES.map(|(name, text)| (name, Cornell::read(text)));
    for (name, boxed) in &boxes {
        let path = dir().join("models").join(format!("{name}.glb"));
        let model = model(name, boxed);
        if update {
            fs::write(&path, &model).expect("the model written");
        }
        let written = fs::read(&path).unwrap_or_default();
        let rewrite = "`GG_UPDATE_REFERENCES=1 cargo test -p showcase cornell` writes it again";
        assert!(
            written == model,
            "{} isn't its box's: {rewrite}",
            path.display()
        );
    }
    // The context finds the models' IDs as it's made, so after they're written.
    let (mut cx, _showcase) = loaded();
    let scene = dir().join("scenes").join("cornell_box.ron");
    let loads = cx.load_scene_file(&scene);
    loads.unwrap_or_else(|error| panic!("{}: {error:#}", scene.display()));
    let environments: Vec<&Environment> = cx.world().query::<&Environment>().collect();
    assert_eq!(environments.len(), 1, "one environment");
    let environment = environments[0];
    assert!(
        (environment.light_scale() - 1.0).abs() < 1e-6,
        "exposed at 1"
    );
    assert_eq!(environment.sky, Sky::ClearColor, "no sky");
    assert!(environment.fog.is_none(), "no fog");
    for order in [1, 2, 3, 4, 1] {
        let (name, boxed) = &boxes[order as usize - 1];
        apply(cx.world_mut(), &Command::View { order });
        shows(cx.world(), order, name, boxed);
    }
}

/// Asserts that `world` sees through the view of `order` and holds its box alone, the one named
/// `name` that `boxed` describes.
fn shows(world: &World, order: u32, name: &str, boxed: &Cornell) {
    let assets = world.assets();
    let cameras = world.query::<(&Camera, &Transform, &View, &Scenery)>();
    let primary: Vec<_> = cameras.filter(|(camera, ..)| camera.primary).collect();
    let &[(camera, transform, view, scenery)] = primary.as_slice() else {
        panic!("{name}: one primary view, not {}", primary.len());
    };
    assert_eq!(view.order, order, "{name}: the view picked");
    let (eye, toward, fov) = boxed.camera;
    let forward = (toward - eye).normalize();
    assert!(
        transform.translation.as_vec3().distance(eye) < 1e-6,
        "{name}: where it sees from"
    );
    assert!(
        (transform.rotation * Vec3::NEG_Z).distance(forward) < 1e-6,
        "{name}: its way"
    );
    assert!(
        (transform.rotation * Vec3::Y).distance(Vec3::Y) < 1e-6,
        "{name}: upright"
    );
    let Projection::Perspective { fov: seen, .. } = camera.projection else {
        panic!("{name}: a perspective camera");
    };
    assert!(
        (seen - to_radians(fov)).abs() < 1e-6,
        "{name}: its field of view"
    );

    let roots: Vec<_> = world.query::<&PrefabRoot>().map(|root| root.0).collect();
    assert_eq!(
        roots,
        [scenery.prefab.expect("its box")],
        "{name}: its box alone"
    );
    assert_eq!(
        assets.prefab_path(roots[0]),
        format!("prefabs/{name}.prefab")
    );
    let models: Vec<_> = world.query::<&ModelRoot>().map(|root| root.0).collect();
    let &[model] = models.as_slice() else {
        panic!("{name}: one model, not {}", models.len());
    };
    assert_eq!(assets.model_path(model), format!("models/{name}.glb"));

    let lit = world.query::<(gg_engine::Entity, &Light)>();
    let mut lights: Vec<(bool, Vec3, Vec3)> = lit
        .map(|(entity, light)| {
            assert!(light.range.is_none(), "{name}: a light of no range");
            let global = world.global_transform(entity).expect("placed");
            let at = match light.kind {
                LightKind::Point => global.matrix.translation.as_vec3(),
                LightKind::Directional => global.rotation * Vec3::NEG_Z,
                LightKind::Spot => panic!("{name}: no spot"),
            };
            (
                light.kind == LightKind::Point,
                at,
                light.color * light.intensity,
            )
        })
        .collect();
    for lamp in &boxed.lights {
        let at = if lamp.point {
            lamp.at
        } else {
            lamp.at.normalize()
        };
        let same = |&(point, there, light): &(bool, Vec3, Vec3)| {
            let off = (light - lamp.light).abs().max_element();
            point == lamp.point
                && there.distance(at) < 1e-5
                && off <= 1e-5 * lamp.light.max_element()
        };
        let found = lights.iter().position(same);
        let found = found.unwrap_or_else(|| panic!("{name}: no light is the file's at {at}"));
        lights.swap_remove(found);
    }
    assert!(
        lights.is_empty(),
        "{name}: lights its file lacks: {lights:?}"
    );
}

/// A Cornell box as its file says, in the format `cornell_box.txt` gives.
struct Cornell {
    /// Where the camera is, a point it looks at, and its field of view from top to bottom, in
    /// degrees.
    camera: (Vec3, Vec3, f32),
    /// Each material's name and what it is.
    materials: Vec<(String, Finish)>,
    /// Each quad's material and corners, counterclockwise seen from the side it faces.
    quads: Vec<(String, [Vec3; 4])>,
    lights: Vec<Lamp>,
}

/// A material of a [`Cornell`] box.
enum Finish {
    /// Lambertian: its reflectance, and the radiance it gives off.
    Matte { reflectance: Vec3, emission: Vec3 },
    /// glTF's metal: its color head-on and its roughness.
    Metal { color: Vec3, roughness: f32 },
    /// glTF's dielectric, of IOR 1.5 and specular factor 1: its base color and its roughness.
    Plastic { color: Vec3, roughness: f32 },
}

/// A light of a [`Cornell`] box, and what it gives at an exposure of 1.
struct Lamp {
    /// A point light, or else the sun.
    point: bool,
    /// Where a point light is, or the way the sun shines, of any length.
    at: Vec3,
    /// A point light's candela, or the sun's lux.
    light: Vec3,
}

impl Cornell {
    fn read(text: &str) -> Self {
        let mut camera = None;
        let (mut materials, mut quads, mut lights) = (Vec::new(), Vec::new(), Vec::new());
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some((&kind, rest)) = words.split_first() else {
                continue;
            };
            let numbers = |from: usize| -> Vec<f32> {
                (rest[from..].iter())
                    .map(|word| word.parse().expect("a number"))
                    .collect()
            };
            let vector = |read: &[f32], at: usize| Vec3::from_slice(&read[at..at + 3]);
            match kind {
                "size" => {}
                "camera" => {
                    let read = numbers(0);
                    camera = Some((vector(&read, 0), vector(&read, 3), read[6]));
                }
                "material" => {
                    let read = numbers(1);
                    let finish = Finish::Matte {
                        reflectance: vector(&read, 0),
                        emission: vector(&read, 3),
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "metal" | "plastic" => {
                    let read = numbers(1);
                    let (color, roughness) = (vector(&read, 0), read[3]);
                    let finish = if kind == "metal" {
                        Finish::Metal { color, roughness }
                    } else {
                        Finish::Plastic { color, roughness }
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "quad" => {
                    let read = numbers(1);
                    let corners = std::array::from_fn(|corner| vector(&read, 3 * corner));
                    quads.push((rest[0].to_owned(), corners));
                }
                "point" | "sun" => {
                    let read = numbers(0);
                    lights.push(Lamp {
                        point: kind == "point",
                        at: vector(&read, 0),
                        light: vector(&read, 3),
                    });
                }
                _ => panic!("no line of a Cornell box starts {kind:?}"),
            }
        }
        Self {
            camera: camera.expect("a camera"),
            materials,
            quads,
            lights,
        }
    }
}

/// The box's model, a GLB: a node and a mesh of each material's quads, its two triangles flat.
///
/// Matte materials are Lambertian, of specular factor 0, their light glTF's emission. Plastic is
/// glTF's dielectric as it stands. Every material is double-sided.
fn model(name: &str, boxed: &Cornell) -> Vec<u8> {
    let mut bin: Vec<u8> = Vec::new();
    let (mut nodes, mut meshes, mut materials) = (Vec::new(), Vec::new(), Vec::new());
    let (mut accessors, mut views) = (Vec::new(), Vec::new());
    let mut glows = false;
    for (material, finish) in &boxed.materials {
        let (mut positions, mut normals) = (Vec::new(), Vec::new());
        for (_, [a, b, c, d]) in boxed.quads.iter().filter(|(of, _)| of == material) {
            for [p, q, r] in [[*a, *b, *c], [*a, *c, *d]] {
                positions.extend([p, q, r]);
                normals.extend([(q - p).cross(r - p).normalize(); 3]);
            }
        }
        if positions.is_empty() {
            continue;
        }
        let low = positions
            .iter()
            .copied()
            .reduce(Vec3::min)
            .expect("a corner");
        let high = positions
            .iter()
            .copied()
            .reduce(Vec3::max)
            .expect("a corner");
        for (vectors, bounds) in [(&positions, Some((low, high))), (&normals, None)] {
            views.push(format!(
                r#"{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34962}}"#,
                bin.len(),
                vectors.len() * size_of::<Vec3>(),
            ));
            let floats = vectors.iter().flat_map(|vector| vector.to_array());
            bin.extend(floats.flat_map(f32::to_le_bytes));
            let bounds = bounds.map_or(String::new(), |(low, high)| {
                format!(r#","min":{},"max":{}"#, list(low), list(high))
            });
            accessors.push(format!(
                r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC3"{bounds}}}"#,
                views.len() - 1,
                vectors.len(),
            ));
        }
        let index = materials.len();
        let (position, normal) = (accessors.len() - 2, accessors.len() - 1);
        meshes.push(format!(
            r#"{{"name":"{material}","primitives":[{{"attributes":{{"POSITION":{position},"NORMAL":{normal}}},"material":{index}}}]}}"#
        ));
        nodes.push(format!(r#"{{"name":"{material}","mesh":{index}}}"#));
        materials.push(match *finish {
            Finish::Matte {
                reflectance,
                emission,
            } => {
                let strength = emission.max_element();
                let specular = r#""KHR_materials_specular":{"specularFactor":0}"#;
                let (emissive, extensions) = if strength > 0.0 {
                    glows = true;
                    let factor = list(emission / strength);
                    let glow = format!(r#""KHR_materials_emissive_strength":{{"emissiveStrength":{strength}}}"#);
                    (format!(r#","emissiveFactor":{factor}"#), format!("{specular},{glow}"))
                } else {
                    (String::new(), specular.to_owned())
                };
                format!(
                    r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{},"metallicFactor":0,"roughnessFactor":1}}{emissive},"doubleSided":true,"extensions":{{{extensions}}}}}"#,
                    opaque(reflectance)
                )
            }
            Finish::Metal { color, roughness } => format!(
                r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{},"metallicFactor":1,"roughnessFactor":{roughness}}},"doubleSided":true}}"#,
                opaque(color)
            ),
            Finish::Plastic { color, roughness } => format!(
                r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{},"metallicFactor":0,"roughnessFactor":{roughness}}},"doubleSided":true}}"#,
                opaque(color)
            ),
        });
    }
    let used = if glows {
        r#""KHR_materials_specular","KHR_materials_emissive_strength""#
    } else {
        r#""KHR_materials_specular""#
    };
    let roots: Vec<String> = (0..nodes.len()).map(|node| node.to_string()).collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"The showcase's tests, from gg-renderer's tests/references/{name}.txt"}},"extensionsUsed":[{used}],"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{}],"materials":[{}],"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#,
        roots.join(","),
        nodes.join(","),
        meshes.join(","),
        materials.join(","),
        accessors.join(","),
        views.join(","),
        bin.len(),
    );
    // A GLB: its header, then its JSON padded with spaces, then its binary chunk. Every chunk
    // starts 4-byte aligned, and the binary chunk is floats.
    let mut json = json.into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let length = 12 + 8 + json.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(length);
    let header = [u32::from_le_bytes(*b"glTF"), 2, length as u32];
    let json_chunk = [json.len() as u32, u32::from_le_bytes(*b"JSON")];
    for word in header.into_iter().chain(json_chunk) {
        glb.extend(word.to_le_bytes());
    }
    glb.extend(json);
    for word in [bin.len() as u32, u32::from_le_bytes(*b"BIN\0")] {
        glb.extend(word.to_le_bytes());
    }
    glb.extend(bin);
    glb
}

/// `vector` as a JSON list.
fn list(vector: Vec3) -> String {
    format!("[{},{},{}]", vector.x, vector.y, vector.z)
}

/// `color` as a glTF factor, opaque.
fn opaque(color: Vec3) -> String {
    format!("[{},{},{},1]", color.x, color.y, color.z)
}
