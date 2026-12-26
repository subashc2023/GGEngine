//! The Cornell boxes that gg-renderer's paths are held to, as the showcase's Cornell scene shows
//! them: a view of each.

use std::fs;

use gg_engine::math::{Vec2, Vec3, to_radians};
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
const BOXES: [(&str, &str); 14] = [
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
    (
        "cornell_box_textured",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_textured.txt"),
    ),
    (
        "cornell_box_smooth",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_smooth.txt"),
    ),
    (
        "cornell_box_glass",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_glass.txt"),
    ),
    (
        "cornell_box_rough_glass",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_rough_glass.txt"),
    ),
    (
        "cornell_box_thin_glass",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_thin_glass.txt"),
    ),
    (
        "cornell_box_coat",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_coat.txt"),
    ),
    (
        "cornell_box_sized_lights",
        include_str!(
            "../../../../crates/gg-renderer/tests/references/cornell_box_sized_lights.txt"
        ),
    ),
    (
        "cornell_box_coat_lights",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_coat_lights.txt"),
    ),
    (
        "cornell_box_cloth",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_cloth.txt"),
    ),
    (
        "cornell_box_fog",
        include_str!("../../../../crates/gg-renderer/tests/references/cornell_box_fog.txt"),
    ),
];

/// The showcase's Cornell scene shows the boxes gg-renderer's paths are held to, a view of each.
///
/// - Each box's models are written from its file, one of each [`Part`], so tools move its blocks,
///   panes and spheres. Each has a node and a mesh of each material's quads and spheres, each
///   quad's triangles flat and each sphere's smooth, as the renderer's test draws them, its
///   textures PNGs sampled at the nearest texel. `GG_UPDATE_REFERENCES=1` writes them again.
/// - The scene is exposed at 1 under no sky, in the fog of the file that has some.
/// - A pick of a view puts its box in place of the last: the box's prefab alone, holding its parts'
///   models, each at its origin, and nothing else to see, and its lights, as its file has them. The
///   view sees through the file's camera. The test picks each view in turn, then the first again.
#[test]
fn the_cornell_scene_shows_the_renderers_boxes() {
    let update = std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1");
    let boxes = BOXES.map(|(name, text)| (name, Cornell::read(text)));
    for (name, boxed) in &boxes {
        for part in boxed.parts() {
            let path = dir().join("models").join(part.file(name));
            let model = model(name, boxed, &part);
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
    }
    // The context finds the models' IDs as it's made, so after they're written.
    let (mut cx, _showcase) = loaded();
    let scene = dir().join("scenes").join("cornell_box.ron");
    let loads = cx.load_scene_file(&scene);
    loads.unwrap_or_else(|error| panic!("{}: {error:#}", scene.display()));
    // One for the scene, and one for the view in fog.
    let environments: Vec<&Environment> = cx.world().query::<&Environment>().collect();
    assert_eq!(environments.len(), 2, "two environments");
    for environment in environments {
        assert!(
            (environment.light_scale() - 1.0).abs() < 1e-6,
            "exposed at 1"
        );
        assert_eq!(environment.sky, Sky::ClearColor, "no sky");
    }
    for order in (1..=boxes.len() as u32).chain([1]) {
        let (name, boxed) = &boxes[order as usize - 1];
        apply(cx.world_mut(), &Command::View { order });
        shows(cx.world(), order, name, boxed);
    }
}

/// Asserts that `world` sees through the view of `order` and holds its box alone, the one named
/// `name` that `boxed` describes.
fn shows(world: &World, order: u32, name: &str, boxed: &Cornell) {
    let assets = world.assets();
    let cameras = world.query::<(gg_engine::Entity, &Camera, &Transform, &View, &Scenery)>();
    let primary: Vec<_> = cameras.filter(|(_, camera, ..)| camera.primary).collect();
    let &[(seeing, camera, transform, view, scenery)] = primary.as_slice() else {
        panic!("{name}: one primary view, not {}", primary.len());
    };
    assert_eq!(view.order, order, "{name}: the view picked");
    // Its color, density, falloff and Henyey-Greenstein's g.
    let environment = world.get::<Environment>(seeing);
    let fog = environment.and_then(|environment| environment.fog);
    let fog = fog.map(|fog| (fog.color, fog.density, fog.falloff, fog.anisotropy));
    let fogged = boxed
        .fog
        .map(|(color, density, g)| (color, density, 0.0, g));
    assert_eq!(fog, fogged, "{name}: its fog");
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
    let mut models: Vec<(&str, Vec3)> = (world.query::<(gg_engine::Entity, &ModelRoot)>())
        .map(|(entity, root)| {
            let global = world.global_transform(entity).expect("placed");
            let at = global.matrix.translation.as_vec3();
            (assets.model_path(root.0), at)
        })
        .collect();
    for part in boxed.parts() {
        let path = format!("models/{}", part.file(name));
        let found = models.iter().position(|(of, _)| *of == path);
        let found = found.unwrap_or_else(|| panic!("{name}: no model of {path}"));
        let (_, at) = models.swap_remove(found);
        assert!(
            at.distance(part.at) < 1e-6,
            "{name}: {path} at {at}, not {}",
            part.at
        );
    }
    assert!(
        models.is_empty(),
        "{name}: models its file lacks: {models:?}"
    );

    let lit = world.query::<(gg_engine::Entity, &Light)>();
    let mut lights: Vec<Lamp> = lit
        .map(|(entity, light)| {
            assert!(light.range.is_none(), "{name}: a light of no range");
            let global = world.global_transform(entity).expect("placed");
            let (at, way) = (
                global.matrix.translation.as_vec3(),
                global.rotation * Vec3::NEG_Z,
            );
            if light.kind == LightKind::Spot {
                assert!(
                    light.inner_cone.to_bits() == light.outer_cone.to_bits(),
                    "{name}: a hard edge"
                );
            }
            // What its kind doesn't read is 0, as the file gives none.
            let (at, way, cone, size) = match light.kind {
                LightKind::Point => (at, Vec3::ZERO, 0.0, light.radius),
                LightKind::Directional => (Vec3::ZERO, way, 0.0, light.angle),
                LightKind::Spot => (at, way, light.outer_cone, light.radius),
            };
            Lamp {
                kind: light.kind,
                at,
                way,
                light: light.color * light.intensity,
                cone,
                size,
            }
        })
        .collect();
    for lamp in &boxed.lights {
        let same = |found: &Lamp| {
            let off = (found.light - lamp.light).abs().max_element();
            found.kind == lamp.kind
                && found.at.distance(lamp.at) < 1e-5
                && found.way.distance(lamp.way) < 1e-5
                && off <= 1e-5 * lamp.light.max_element()
                && (found.cone - lamp.cone).abs() < 1e-6
                && (found.size - lamp.size).abs() < 1e-6
        };
        let found = lights.iter().position(same);
        let found = found.unwrap_or_else(|| panic!("{name}: no light is the file's {lamp:?}"));
        lights.swap_remove(found);
    }
    assert!(
        lights.is_empty(),
        "{name}: lights its file lacks: {lights:?}"
    );
}

/// A Cornell box as its file says, in the format `cornell_box.txt` gives, with the textures
/// `cornell_box_textured.txt` adds, the spheres `cornell_box_smooth.txt` adds, the glass
/// `cornell_box_glass.txt` adds, the lights' sizes `cornell_box_sized_lights.txt` adds and the fog
/// `cornell_box_fog.txt` adds.
struct Cornell {
    /// Where the camera is, a point it looks at, and its field of view from top to bottom, in
    /// degrees.
    camera: (Vec3, Vec3, f32),
    /// Each material's name and what it is.
    materials: Vec<(String, Finish)>,
    /// Each texture's name and texels.
    textures: Vec<(String, Texture)>,
    /// Each material's maps: the material, glTF's slot, the texture and its scale.
    maps: Vec<(String, Slot, String, f32)>,
    /// Each quad's material, corners, counterclockwise seen from the side it faces, and texture
    /// coordinates, if its line gives them.
    quads: Vec<(String, [Vec3; 4], Option<[Vec2; 4]>)>,
    spheres: Vec<Sphere>,
    lights: Vec<Lamp>,
    /// Its fog's color, density and Henyey-Greenstein's g.
    fog: Option<(Vec3, f32, f32)>,
}

/// A part of a [`Cornell`] box that its prefab places as a model of its own, because tools change
/// no model's nodes: the shell of its walls, ceiling and lights, or a block, a pane or a sphere.
struct Part {
    /// What its entity is named, as "White block 2". `None` for the shell.
    name: Option<String>,
    /// Its model's origin in the box, where its prefab places it: the middle of its bounds' bottom,
    /// or a sphere's middle. The shell's is the box's.
    at: Vec3,
    /// Its quads and spheres, by index in the box's.
    quads: Vec<usize>,
    spheres: Vec<usize>,
}

impl Part {
    /// Its model's file: the box's name, then its own in snake case, as
    /// `cornell_box_white_block_2.glb`. The shell's is the box's name alone.
    fn file(&self, boxed: &str) -> String {
        match &self.name {
            None => format!("{boxed}.glb"),
            Some(name) => format!("{boxed}_{}.glb", name.to_lowercase().replace(' ', "_")),
        }
    }
}

impl Cornell {
    /// Its parts, the shell first, then its other solids in the file's order, then its spheres.
    ///
    /// Quads sharing a corner are one solid's. The solid of the most quads is the shell. Another
    /// is a block, or a pane if it's a quad alone, named by its first quad's material. A name
    /// another part has already takes a number, from 2.
    fn parts(&self) -> Vec<Part> {
        let mut solids: Vec<Vec<usize>> = Vec::new();
        for (i, (_, corners, _)) in self.quads.iter().enumerate() {
            let touches = |solid: &Vec<usize>| {
                (solid.iter()).any(|&j| self.quads[j].1.iter().any(|at| corners.contains(at)))
            };
            let mut solid = vec![i];
            while let Some(at) = solids.iter().position(touches) {
                solid.extend(solids.remove(at));
            }
            solid.sort_unstable();
            solids.push(solid);
        }
        solids.sort_unstable_by_key(|solid| solid[0]);
        let shell = (0..solids.len()).max_by_key(|&at| (solids[at].len(), usize::MAX - at));
        let mut parts = vec![Part {
            name: None,
            at: Vec3::ZERO,
            quads: shell.map(|at| solids.remove(at)).unwrap_or_default(),
            spheres: Vec::new(),
        }];
        let mut names: Vec<String> = Vec::new();
        let mut named = |material: &str, kind: &str| {
            let mut name = format!("{material} {kind}");
            name[..1].make_ascii_uppercase();
            let taken = names.iter().filter(|other| **other == name).count();
            names.push(name.clone());
            if taken > 0 {
                name += &format!(" {}", taken + 1);
            }
            Some(name)
        };
        for solid in solids {
            let corners = solid.iter().flat_map(|&quad| self.quads[quad].1);
            let low = corners.clone().reduce(Vec3::min).expect("a corner");
            let high = corners.reduce(Vec3::max).expect("a corner");
            let kind = if solid.len() == 1 { "pane" } else { "block" };
            parts.push(Part {
                name: named(&self.quads[solid[0]].0, kind),
                at: Vec3::new((low.x + high.x) / 2.0, low.y, (low.z + high.z) / 2.0),
                quads: solid,
                spheres: Vec::new(),
            });
        }
        for (i, sphere) in self.spheres.iter().enumerate() {
            parts.push(Part {
                name: named(&sphere.material, "sphere"),
                at: sphere.center,
                quads: Vec::new(),
                spheres: vec![i],
            });
        }
        parts
    }
}

/// A smooth sphere of a [`Cornell`] box, laid out as `cornell_box_smooth.txt` says.
struct Sphere {
    material: String,
    center: Vec3,
    radius: f32,
    /// Its columns about +Y and its rows down it.
    segments: u32,
    rings: u32,
    /// How many times its texture coordinates run about it and down it.
    repeats: Vec2,
}

impl Sphere {
    /// Its triangles' corners, three a triangle: each one's place, its normal out from the middle,
    /// and its texture coordinates.
    fn corners(&self) -> Vec<(Vec3, Vec3, Vec2)> {
        use std::f64::consts::{PI, TAU};
        let [segments, rings] = [self.segments, self.rings];
        // The way out to corner (i, j), from +Y down and from +Z toward +X; the poles exactly.
        let out = |i: u32, j: u32| {
            if j == 0 || j == rings {
                return if j == 0 { Vec3::Y } else { Vec3::NEG_Y };
            }
            let theta = PI * f64::from(j) / f64::from(rings);
            let phi = TAU * f64::from(i) / f64::from(segments);
            let (sin, cos) = (gg_engine::math::libm::sin, gg_engine::math::libm::cos);
            let way = [sin(theta) * sin(phi), cos(theta), sin(theta) * cos(phi)];
            Vec3::from_array(way.map(|part| part as f32))
        };
        let uv = |i: f32, j: f32| self.repeats * Vec2::new(i / segments as f32, j / rings as f32);
        let corner = |normal: Vec3, uv: Vec2| (self.center + self.radius * normal, normal, uv);
        let at = |i: u32, j: u32| corner(out(i, j), uv(i as f32, j as f32));
        let mut corners = Vec::new();
        for i in 0..segments {
            // The poles' corners, each its column's own.
            let middle = i as f32 + 0.5;
            let top = corner(Vec3::Y, uv(middle, 0.0));
            let bottom = corner(Vec3::NEG_Y, uv(middle, rings as f32));
            corners.extend([top, at(i, 1), at(i + 1, 1)]);
            corners.extend([bottom, at(i + 1, rings - 1), at(i, rings - 1)]);
            for j in 1..rings - 1 {
                let [a, b, c, d] = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
                if (i + j) % 2 == 0 {
                    corners.extend([a, d, c, a, c, b]);
                } else {
                    corners.extend([a, d, b, b, d, c]);
                }
            }
        }
        corners
    }
}

/// A texture of a [`Cornell`] box, sampled at the nearest texel.
struct Texture {
    size: [u32; 2],
    /// A normal map's, its X and Y a texel, else bytes, R, G and B a texel.
    normal: bool,
    /// glTF's wrap mode.
    wrap: u32,
    texels: Vec<f32>,
}

impl Texture {
    /// Its texels as a PNG: a normal map's X, Y and Z, its Z what X and Y leave of a unit's
    /// length, each stored as (N + 1) / 2 in a byte, as models' normal maps are.
    fn png(&self) -> Vec<u8> {
        let rgba: Vec<u8> = if self.normal {
            let bytes = |n: f32| ((n + 1.0) / 2.0 * 255.0).round() as u8;
            (self.texels.as_chunks::<2>().0.iter())
                .flat_map(|&[x, y]| {
                    let z = (1.0 - x * x - y * y).max(0.0).sqrt();
                    [bytes(x), bytes(y), bytes(z), 255]
                })
                .collect()
        } else {
            (self.texels.as_chunks::<3>().0.iter())
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255.0].map(|byte| byte as u8))
                .collect()
        };
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, self.size[0], self.size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("a PNG's header");
        writer.write_image_data(&rgba).expect("the texels");
        writer.finish().expect("a PNG");
        file
    }
}

/// What a map of a [`Cornell`] box's material fills: glTF's base color, metallic-roughness,
/// normal or emissive texture.
#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Color,
    Surface,
    Normal,
    Emission,
}

/// A material of a [`Cornell`] box.
enum Finish {
    /// Lambertian: its reflectance, and the radiance it gives off.
    Matte { reflectance: Vec3, emission: Vec3 },
    /// glTF's metal: its color head-on and its roughness.
    Metal { color: Vec3, roughness: f32 },
    /// glTF's dielectric, of IOR 1.5 and specular factor 1: its base color and its roughness.
    Plastic { color: Vec3, roughness: f32 },
    /// glTF's metallic-roughness material whole: its base color, metallic and roughness, its IOR,
    /// specular factor and color, its clearcoat's factor and roughness, its sheen's color and
    /// roughness, if it has one, and the share and color of the diffuse light it lets through, if it
    /// lets some.
    Layered {
        color: Vec3,
        metallic: f32,
        roughness: f32,
        ior: f32,
        specular: f32,
        tint: Vec3,
        coat: [f32; 2],
        sheen: Option<(Vec3, f32)>,
        through: Option<(f32, Vec3)>,
    },
    /// A solid's glass, glTF's transmission of 1 in a volume: its base color, roughness and IOR,
    /// and the attenuation color it takes on each distance, if it absorbs.
    Glass {
        color: Vec3,
        roughness: f32,
        ior: f32,
        absorbs: Option<(Vec3, f32)>,
    },
    /// A thin wall's glass, glTF's transmission of 1 without a volume: its base color, roughness
    /// and IOR.
    Pane {
        color: Vec3,
        roughness: f32,
        ior: f32,
    },
}

/// A light of a [`Cornell`] box, and what it gives at an exposure of 1.
#[derive(Debug)]
struct Lamp {
    kind: LightKind,
    /// Where a point light or a spot is: 0 for the sun.
    at: Vec3,
    /// The way a spot or the sun shines, a unit: 0 for a point light.
    way: Vec3,
    /// A point light's or a spot's candela, or the sun's lux.
    light: Vec3,
    /// The angle of a spot's hard edge from its way, in radians.
    cone: f32,
    /// The radius of a point light or a spot, or the angle the sun's disk spans, in radians: 0 for
    /// none.
    size: f32,
}

impl Cornell {
    fn read(text: &str) -> Self {
        let mut camera = None;
        let (mut materials, mut quads, mut lights) = (Vec::new(), Vec::new(), Vec::new());
        let (mut spheres, mut fog) = (Vec::new(), None);
        let (mut textures, mut maps): (Vec<(String, Texture)>, _) = (Vec::new(), Vec::new());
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
                "layered" => {
                    let read = numbers(1);
                    assert!(
                        matches!(read.len(), 12 | 16 | 20),
                        "a layered material takes 12 numbers, 16 with a sheen, or 20 that lets \
                         light through too"
                    );
                    let finish = Finish::Layered {
                        color: vector(&read, 0),
                        metallic: read[3],
                        roughness: read[4],
                        ior: read[5],
                        specular: read[6],
                        tint: vector(&read, 7),
                        coat: [read[10], read[11]],
                        sheen: (read.len() >= 16)
                            .then(|| (vector(&read, 12), read[15]))
                            .filter(|(color, _)| *color != Vec3::ZERO),
                        through: (read.len() == 20).then(|| (read[16], vector(&read, 17))),
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "glass" => {
                    let read = numbers(1);
                    assert!(
                        matches!(read.len(), 5 | 9),
                        "glass takes 5 numbers, or 9 with what it absorbs"
                    );
                    let finish = Finish::Glass {
                        color: vector(&read, 0),
                        roughness: read[3],
                        ior: read[4],
                        absorbs: (read.len() == 9).then(|| (vector(&read, 5), read[8])),
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "pane" => {
                    let read = numbers(1);
                    assert_eq!(read.len(), 5, "a pane takes 5 numbers");
                    let finish = Finish::Pane {
                        color: vector(&read, 0),
                        roughness: read[3],
                        ior: read[4],
                    };
                    materials.push((rest[0].to_owned(), finish));
                }
                "texture" => {
                    let size = |word: &str| word.parse().expect("a size in texels");
                    // glTF's REPEAT, CLAMP_TO_EDGE and MIRRORED_REPEAT.
                    let wrap = match rest[4] {
                        "repeat" => 10497,
                        "extend" => 33071,
                        "mirror" => 33648,
                        wrap => panic!("no texture wrapping {wrap:?}"),
                    };
                    let texture = Texture {
                        size: [size(rest[1]), size(rest[2])],
                        normal: rest[3] == "normal",
                        wrap,
                        texels: Vec::new(),
                    };
                    textures.push((rest[0].to_owned(), texture));
                }
                "texels" => {
                    let (_, texture) = textures.last_mut().expect("texels after a texture");
                    texture.texels.extend(numbers(0));
                }
                "map" => {
                    let slot = match rest[1] {
                        "color" => Slot::Color,
                        "surface" => Slot::Surface,
                        "normal" => Slot::Normal,
                        "emission" => Slot::Emission,
                        slot => panic!("no map of slot {slot:?}"),
                    };
                    let scale = rest
                        .get(3)
                        .map_or(1.0, |scale| scale.parse().expect("a scale"));
                    maps.push((rest[0].to_owned(), slot, rest[2].to_owned(), scale));
                }
                "quad" => {
                    let read = numbers(1);
                    // Each corner's X, Y and Z, or those and its U and V.
                    let stride = if read.len() == 20 { 5 } else { 3 };
                    let corners = std::array::from_fn(|corner| vector(&read, stride * corner));
                    let uvs = (stride == 5).then(|| {
                        std::array::from_fn(|corner| {
                            Vec2::from_slice(&read[stride * corner + 3..stride * corner + 5])
                        })
                    });
                    quads.push((rest[0].to_owned(), corners, uvs));
                }
                "sphere" => {
                    let read = numbers(1);
                    // Its middle and radius, its columns and rows, and its texture's repeats.
                    let repeats = match read.len() {
                        6 => Vec2::ONE,
                        8 => Vec2::new(read[6], read[7]),
                        count => panic!("a sphere of {count} numbers: 6, or 8 with repeats"),
                    };
                    let count = |word: &str| word.parse().expect("a count");
                    spheres.push(Sphere {
                        material: rest[0].to_owned(),
                        center: vector(&read, 0),
                        radius: read[3],
                        segments: count(rest[5]),
                        rings: count(rest[6]),
                        repeats,
                    });
                }
                "point" | "sun" => {
                    let read = numbers(0);
                    let size = read.get(6).copied().unwrap_or(0.0);
                    let (at, light) = (vector(&read, 0), vector(&read, 3));
                    lights.push(if kind == "point" {
                        Lamp {
                            kind: LightKind::Point,
                            at,
                            way: Vec3::ZERO,
                            light,
                            cone: 0.0,
                            size,
                        }
                    } else {
                        Lamp {
                            kind: LightKind::Directional,
                            at: Vec3::ZERO,
                            way: at.normalize(),
                            light,
                            cone: 0.0,
                            size: to_radians(size),
                        }
                    });
                }
                "spot" => {
                    let read = numbers(0);
                    lights.push(Lamp {
                        kind: LightKind::Spot,
                        at: vector(&read, 0),
                        way: vector(&read, 3).normalize(),
                        light: vector(&read, 6),
                        cone: to_radians(read[9]),
                        size: read[10],
                    });
                }
                "fog" => {
                    let read = numbers(0);
                    fog = Some((vector(&read, 0), read[3], read[4]));
                }
                _ => panic!("no line of a Cornell box starts {kind:?}"),
            }
        }
        Self {
            camera: camera.expect("a camera"),
            materials,
            textures,
            maps,
            quads,
            spheres,
            lights,
            fog,
        }
    }
}

/// The model of `part` of the box, a GLB, its corners less the part's origin: a node and a mesh of
/// each material's quads, its two triangles flat, and spheres, smooth, with their texture
/// coordinates where its file gives them, and the textures its materials map as PNGs. A mesh with
/// texture coordinates has them at every corner: 0 at a quad's that has none.
///
/// Matte materials are Lambertian, of specular factor 0, their light glTF's emission. Plastic is
/// glTF's dielectric as it stands. Glass is a solid's: KHR_materials_transmission's factor 1, its
/// IOR KHR_materials_ior's, in a volume of KHR_materials_volume's, of a thickness of 0.1, which
/// paths traced don't read. Every material is double-sided. Every texture is sampled at the
/// nearest texel, as the renderer's test samples it. A normal-mapped mesh has no TANGENTs, so the
/// engine gives it MikkTSpace's, as glTF says.
fn model(name: &str, boxed: &Cornell, part: &Part) -> Vec<u8> {
    let mut bin: Vec<u8> = Vec::new();
    let (mut nodes, mut meshes, mut materials) = (Vec::new(), Vec::new(), Vec::new());
    let (mut accessors, mut views) = (Vec::new(), Vec::new());
    let (mut glows, mut glass, mut solid) = (false, false, false);
    let (mut layered, mut cloth, mut translucent) = (false, false, false);
    let quads = || part.quads.iter().map(|&quad| &boxed.quads[quad]);
    let spheres = || part.spheres.iter().map(|&sphere| &boxed.spheres[sphere]);
    // The textures the part's materials map, in the box's order.
    let shown = |material: &String| {
        quads().any(|(of, ..)| of == material) || spheres().any(|of| of.material == *material)
    };
    let used: Vec<usize> = (0..boxed.textures.len())
        .filter(|&texture| {
            (boxed.maps.iter())
                .any(|(material, _, of, _)| *of == boxed.textures[texture].0 && shown(material))
        })
        .collect();
    for (material, finish) in &boxed.materials {
        let (mut positions, mut normals, mut uvs) = (Vec::new(), Vec::new(), Vec::new());
        for (_, corners, quad_uvs) in quads().filter(|(of, ..)| of == material) {
            for triangle in [[0, 1, 2], [0, 2, 3]] {
                let [p, q, r] = triangle.map(|at| corners[at]);
                positions.extend([p, q, r].map(|corner| corner - part.at));
                normals.extend([(q - p).cross(r - p).normalize(); 3]);
                uvs.extend(triangle.map(|at| quad_uvs.map(|quad_uvs| quad_uvs[at])));
            }
        }
        for sphere in spheres().filter(|sphere| sphere.material == *material) {
            for (position, normal, uv) in sphere.corners() {
                positions.push(position - part.at);
                normals.push(normal);
                uvs.push(Some(uv));
            }
        }
        if positions.is_empty() {
            continue;
        }
        let uvs: Vec<Vec2> = if uvs.iter().any(Option::is_some) {
            uvs.into_iter().map(Option::unwrap_or_default).collect()
        } else {
            Vec::new()
        };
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
        let mut attributes = format!(r#""POSITION":{position},"NORMAL":{normal}"#);
        if !uvs.is_empty() {
            views.push(format!(
                r#"{{"buffer":0,"byteOffset":{},"byteLength":{},"target":34962}}"#,
                bin.len(),
                uvs.len() * size_of::<Vec2>(),
            ));
            let floats = uvs.iter().flat_map(|uv| uv.to_array());
            bin.extend(floats.flat_map(f32::to_le_bytes));
            accessors.push(format!(
                r#"{{"bufferView":{},"componentType":5126,"count":{},"type":"VEC2"}}"#,
                views.len() - 1,
                uvs.len(),
            ));
            attributes += &format!(r#","TEXCOORD_0":{}"#, accessors.len() - 1);
        }
        meshes.push(format!(
            r#"{{"name":"{material}","primitives":[{{"attributes":{{{attributes}}},"material":{index}}}]}}"#
        ));
        nodes.push(format!(r#"{{"name":"{material}","mesh":{index}}}"#));
        // The material's map in `slot`: its texture's index and its scale.
        let mapped = |slot: Slot| {
            let (.., texture, scale) =
                (boxed.maps.iter()).find(|(of, filled, ..)| of == material && *filled == slot)?;
            let index = boxed.textures.iter().position(|(name, _)| name == texture);
            let index = index.expect("a map's texture");
            Some((used.binary_search(&index).expect("a used texture"), *scale))
        };
        let texture = |slot: Slot, key: &str| {
            mapped(slot).map_or(String::new(), |(index, _)| {
                format!(r#","{key}":{{"index":{index}}}"#)
            })
        };
        let base = texture(Slot::Color, "baseColorTexture");
        let surface = texture(Slot::Surface, "metallicRoughnessTexture");
        let normal = mapped(Slot::Normal).map_or(String::new(), |(index, scale)| {
            format!(r#","normalTexture":{{"index":{index},"scale":{scale}}}"#)
        });
        let glow = texture(Slot::Emission, "emissiveTexture");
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
                    r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":0,"roughnessFactor":1}}{normal}{emissive}{glow},"doubleSided":true,"extensions":{{{extensions}}}}}"#,
                    opaque(reflectance)
                )
            }
            Finish::Metal { color, roughness } => format!(
                r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":1,"roughnessFactor":{roughness}{surface}}}{normal},"doubleSided":true}}"#,
                opaque(color)
            ),
            Finish::Plastic { color, roughness } => format!(
                r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":0,"roughnessFactor":{roughness}{surface}}}{normal},"doubleSided":true}}"#,
                opaque(color)
            ),
            Finish::Layered {
                color,
                metallic,
                roughness,
                ior,
                specular,
                tint,
                coat: [coat, coat_roughness],
                sheen,
                through,
            } => {
                layered = true;
                let mut extensions = format!(
                    r#""KHR_materials_ior":{{"ior":{ior}}},"KHR_materials_specular":{{"specularFactor":{specular},"specularColorFactor":{}}}"#,
                    list(tint)
                );
                if coat > 0.0 {
                    extensions += &format!(
                        r#","KHR_materials_clearcoat":{{"clearcoatFactor":{coat},"clearcoatRoughnessFactor":{coat_roughness}}}"#
                    );
                }
                if let Some((color, roughness)) = sheen {
                    cloth = true;
                    extensions += &format!(
                        r#","KHR_materials_sheen":{{"sheenColorFactor":{},"sheenRoughnessFactor":{roughness}}}"#,
                        list(color)
                    );
                }
                if let Some((share, color)) = through {
                    translucent = true;
                    extensions += &format!(
                        r#","KHR_materials_diffuse_transmission":{{"diffuseTransmissionFactor":{share},"diffuseTransmissionColorFactor":{}}}"#,
                        list(color)
                    );
                }
                format!(
                    r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":{metallic},"roughnessFactor":{roughness}{surface}}}{normal},"doubleSided":true,"extensions":{{{extensions}}}}}"#,
                    opaque(color)
                )
            }
            Finish::Glass {
                color,
                roughness,
                ior,
                absorbs,
            } => {
                glass = true;
                solid = true;
                let absorbs = absorbs.map_or(String::new(), |(color, distance)| {
                    format!(
                        r#","attenuationColor":{},"attenuationDistance":{distance}"#,
                        list(color)
                    )
                });
                let extensions = format!(
                    r#""KHR_materials_transmission":{{"transmissionFactor":1}},"KHR_materials_ior":{{"ior":{ior}}},"KHR_materials_volume":{{"thicknessFactor":0.1{absorbs}}}"#
                );
                format!(
                    r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":0,"roughnessFactor":{roughness}{surface}}}{normal},"doubleSided":true,"extensions":{{{extensions}}}}}"#,
                    opaque(color)
                )
            }
            Finish::Pane {
                color,
                roughness,
                ior,
            } => {
                glass = true;
                let extensions = format!(
                    r#""KHR_materials_transmission":{{"transmissionFactor":1}},"KHR_materials_ior":{{"ior":{ior}}}"#
                );
                format!(
                    r#"{{"name":"{material}","pbrMetallicRoughness":{{"baseColorFactor":{}{base},"metallicFactor":0,"roughnessFactor":{roughness}{surface}}}{normal},"doubleSided":true,"extensions":{{{extensions}}}}}"#,
                    opaque(color)
                )
            }
        });
    }
    // The textures, past the meshes' floats: a PNG, a buffer view and a sampler each. Its sampler
    // takes the nearest texel of the nearest level.
    let (mut images, mut samplers, mut textures) = (Vec::new(), Vec::new(), Vec::new());
    for (i, &texture) in used.iter().enumerate() {
        let png = boxed.textures[texture].1.png();
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
            bin.len(),
            png.len(),
        ));
        bin.extend(png);
        bin.resize(bin.len().next_multiple_of(4), 0);
        images.push(format!(
            r#"{{"bufferView":{},"mimeType":"image/png"}}"#,
            views.len() - 1
        ));
        samplers.push(format!(
            r#"{{"magFilter":9728,"minFilter":9984,"wrapS":{wrap},"wrapT":{wrap}}}"#,
            wrap = boxed.textures[texture].1.wrap
        ));
        textures.push(format!(r#"{{"source":{i},"sampler":{i}}}"#));
    }
    let textured = if textures.is_empty() {
        String::new()
    } else {
        format!(
            r#","images":[{}],"samplers":[{}],"textures":[{}]"#,
            images.join(","),
            samplers.join(","),
            textures.join(","),
        )
    };
    let mut used = r#""KHR_materials_specular""#.to_owned();
    if glows {
        used += r#","KHR_materials_emissive_strength""#;
    }
    if glass {
        used += r#","KHR_materials_transmission","KHR_materials_ior""#;
    }
    if solid {
        used += r#","KHR_materials_volume""#;
    }
    if layered {
        used += r#","KHR_materials_ior","KHR_materials_clearcoat""#;
    }
    if cloth {
        used += r#","KHR_materials_sheen""#;
    }
    if translucent {
        used += r#","KHR_materials_diffuse_transmission""#;
    }
    let roots: Vec<String> = (0..nodes.len()).map(|node| node.to_string()).collect();
    let json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"The showcase's tests, from gg-renderer's tests/references/{name}.txt"}},"extensionsUsed":[{used}],"scene":0,"scenes":[{{"nodes":[{}]}}],"nodes":[{}],"meshes":[{}],"materials":[{}]{textured},"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]}}"#,
        roots.join(","),
        nodes.join(","),
        meshes.join(","),
        materials.join(","),
        accessors.join(","),
        views.join(","),
        bin.len(),
    );
    // A GLB: its header, then its JSON padded with spaces, then its binary chunk. Every chunk
    // starts 4-byte aligned, and the binary chunk is floats, then PNGs padded to 4 bytes.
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
