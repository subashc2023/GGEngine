use gg_core::math::DVec3;

use super::*;
use crate::image::{Compressed, tests::ktx2};
use gg_renderer::ModelVertex;

/// Builds a model of two parts and the KTX2 of its images.
///
/// The first part is a spot light. Under it, a part draws a primitive of two levels with a masked
/// material. The material samples two images: colors and a normal map. Each image's KTX2 is a block
/// 4 texels square, BC7 of sRGB and BC5.
fn model() -> (Imported, Vec<Vec<u8>>) {
    let colors = ktx2(Compressed::Bc7Srgb.vulkan(), [4, 4], &[vec![7; 16]], true);
    let normals = ktx2(Compressed::Bc5.vulkan(), [4, 4], &[vec![9; 16]], true);
    let sampled = |image, wrap| {
        Some(Sampling {
            image,
            nearest: true,
            wrap,
        })
    };
    let corners = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    let colors_of = [[1.0; 4], [0.5; 4], [0.25; 4], [0.0, 0.0, 0.0, 1.0]];
    let vertices: Vec<_> = (corners.iter().zip(colors_of))
        .map(|(&[x, y], color)| ModelVertex {
            position: Vec3::new(x, y, 0.0),
            uv: Vec2::new(x, y),
            color: color.into(),
            normal: Vec3::Z,
            tangent: gg_core::math::Vec4::new(1.0, 0.0, 0.0, -1.0),
        })
        .collect();
    let levels = vec![
        Lod {
            start: 0,
            count: 6,
            error: 0.0,
        },
        Lod {
            start: 6,
            count: 3,
            error: 0.5,
        },
    ];
    let indices = vec![0, 1, 2, 2, 1, 3, 0, 1, 2];
    let mut mesh = ModelMesh::pack("square", &vertices, indices, levels).expect("a mesh");
    // A meshlet for each level: both triangles, then one.
    let meshlet = |vertices, vertex_count, triangles, triangle_count| Meshlet {
        vertices,
        vertex_count,
        triangles,
        triangle_count,
        center: Vec3::new(0.5, 0.5, 0.0),
        radius: 0.75,
        cone: [0, 0, 127, -20],
    };
    mesh.meshlets = Meshlets {
        meshlets: vec![meshlet(0, 4, 0, 2), meshlet(4, 3, 8, 1)],
        vertices: vec![0, 1, 2, 3, 0, 1, 2],
        triangles: vec![0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0],
        levels: vec![[0, 1], [1, 1]],
    };
    let primitive = Primitive {
        name: "square/0".to_owned(),
        positions: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        normals: Vec::new(),
        tangents: Vec::new(),
        indices: Vec::new(),
        mesh: Some(mesh),
        material: Material {
            base_color: [1.0, 0.5, 0.25, 1.0],
            workflow: Workflow::MetallicRoughness {
                metallic: 0.25,
                roughness: 0.75,
            },
            normal_scale: 0.5,
            occlusion_strength: 0.125,
            emissive: [2.0, 0.0, 1.0],
            textures: [
                sampled(0, Wrap::Mirror),
                None,
                sampled(1, Wrap::Clamp),
                None,
                sampled(0, Wrap::Repeat),
                None,
                None,
                sampled(1, Wrap::Clamp),
                sampled(0, Wrap::Mirror),
                None,
                None,
                sampled(0, Wrap::Repeat),
            ],
            alpha: AlphaMode::Mask { cutoff: 0.25 },
            double_sided: true,
            unlit: true,
            tint: false,
            transmission: 0.5,
            volume: Some(Volume {
                attenuation_color: Vec3::new(0.5, 0.75, 1.0),
                attenuation_distance: f32::INFINITY,
            }),
            ior: 1.75,
            specular: 0.25,
            specular_color: [2.0, 0.5, 0.0],
            clearcoat: Some(Clearcoat {
                factor: 0.75,
                roughness: 0.125,
                normal_scale: -2.0,
            }),
            sheen: Some(Sheen {
                color: [0.25, 0.5, 1.0],
                roughness: 0.625,
            }),
            translucency: Some(Translucency {
                factor: 0.375,
                color: [0.75, 1.0, 0.125],
            }),
        },
        joints: Vec::new(),
        weights: Vec::new(),
        reach: None,
    };
    let turned = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        rotation: Quat::from_rotation_y(0.1),
        scale: Vec3::new(1.0, -2.0, 0.5),
    };
    let spot = Light {
        kind: LightKind::Spot,
        color: Vec3::new(1.0, 0.5, 0.25),
        intensity: 30.0,
        range: Some(8.0),
        inner_cone: 0.25,
        outer_cone: 0.5,
        radius: 0.03,
        ..Light::default()
    };
    let parts = vec![
        Part {
            name: Some(Arc::from("lamp")),
            transform: turned,
            parent: None,
            primitive: None,
            light: Some(spot),
            skin: None,
        },
        Part {
            name: None,
            transform: Transform::IDENTITY,
            parent: Some(0),
            primitive: Some(0),
            light: None,
            skin: None,
        },
        Part {
            name: None,
            transform: Transform::IDENTITY,
            parent: Some(0),
            primitive: Some(1),
            light: None,
            skin: Some(0),
        },
    ];
    // The same primitive again, skinned and of specular and glossiness.
    let mut glossy = primitive.clone();
    glossy.name = "square/1".to_owned();
    glossy.material.workflow = Workflow::SpecularGlossiness {
        specular: Vec3::new(0.5, 0.25, 0.125),
        glossiness: 0.625,
    };
    let glossy_mesh = glossy.mesh.as_mut().expect("a mesh");
    glossy_mesh.meshlets = Meshlets::default();
    glossy_mesh.skin =
        vec![SkinVertex::new([0, 1, 0, 0], [0.5, 0.5, 0.0, 0.0]); glossy_mesh.vertices.len()];
    let read = |image: &Vec<u8>| crate::image::read_ktx2(image.clone()).expect("a texture");
    let imported = Imported {
        parts,
        primitives: vec![primitive, glossy],
        images: vec![read(&colors), read(&normals)],
        ignored: vec!["1 camera".to_owned()],
        skins: vec![Skin {
            joints: vec![0, 1],
            inverse_binds: vec![Mat4::IDENTITY, Mat4::from_rotation_x(0.5)],
        }],
        clips: vec![Clip::new(
            "Wave".to_owned(),
            2.0,
            vec![
                Channel {
                    part: 1,
                    path: Moved::Rotation,
                    interpolation: Interpolation::CubicSpline,
                    times: vec![0.0, 2.0],
                    values: [[0.0; 4], [0.0, 0.0, 0.0, 1.0], [0.0; 4]]
                        .repeat(2)
                        .concat(),
                },
                Channel {
                    part: 0,
                    path: Moved::Scale,
                    interpolation: Interpolation::Step,
                    times: vec![0.5],
                    values: vec![2.0, 2.0, 2.0],
                },
            ],
        )],
        said: Vec::new(),
    };
    (imported, vec![colors, normals])
}

#[test]
fn a_cooked_model_reads_back_as_it_was_written() {
    let (imported, images) = model();
    let bytes = encode(&imported, &images);
    let read = decode("m", Path::new("m.glb"), &bytes).expect("a cooked model");
    assert_eq!(read, imported);
    // Without its clearcoat, whose factors and textures are then left out: 3 floats, and 3 images
    // and how each is sampled.
    let mut bare = imported.clone();
    let material = &mut bare.primitives[0].material;
    material.clearcoat = None;
    material.textures[Slot::ClearcoatNormal as usize] = None;
    let shorter = encode(&bare, &images);
    assert_eq!(bytes.len() - shorter.len(), 3 * 4 + 3 * (4 + 2));
    let read = decode("m", Path::new("m.glb"), &shorter).expect("a model without a clearcoat");
    assert_eq!(read, bare);
    // Without its sheen: 4 floats and 2 images left out, and the clearcoat's kept.
    let mut plain = imported.clone();
    let material = &mut plain.primitives[0].material;
    material.sheen = None;
    material.textures[Slot::Sheen as usize] = None;
    let shorter = encode(&plain, &images);
    assert_eq!(bytes.len() - shorter.len(), 4 * 4 + 2 * (4 + 2));
    let read = decode("m", Path::new("m.glb"), &shorter).expect("a model without a sheen");
    assert_eq!(read, plain);
    // Letting no diffuse light through: 4 floats and 2 images left out.
    let mut opaque = imported.clone();
    let material = &mut opaque.primitives[0].material;
    material.translucency = None;
    material.textures[Slot::TranslucentColor as usize] = None;
    let shorter = encode(&opaque, &images);
    assert_eq!(bytes.len() - shorter.len(), 4 * 4 + 2 * (4 + 2));
    let read = decode("m", Path::new("m.glb"), &shorter).expect("a model that lets none through");
    assert_eq!(read, opaque);
    // Its normal map as BC7 of values: the cooker keeps a DDS image's blocks.
    let bc7 = ktx2(Compressed::Bc7Unorm.vulkan(), [4, 4], &[vec![9; 16]], true);
    let mut kept = imported.clone();
    kept.images[1] = crate::image::read_ktx2(bc7.clone()).expect("a texture");
    let bytes = encode(&kept, &[images[0].clone(), bc7]);
    let read = decode("m", Path::new("m.glb"), &bytes).expect("a BC7 normal map");
    assert_eq!(read, kept);
    // Its floats' bits. The world hash reads them through the model's nodes.
    let rotation = read.parts[0]
        .transform
        .rotation
        .to_array()
        .map(f32::to_bits);
    assert_eq!(
        rotation,
        imported.parts[0]
            .transform
            .rotation
            .to_array()
            .map(f32::to_bits)
    );
}

#[test]
fn a_cooked_model_that_doesnt_hold_together_is_refused() {
    let (imported, images) = model();
    let good = encode(&imported, &images);
    let mut cases: Vec<(&str, Vec<u8>)> = vec![
        ("cut short", good[..good.len() - 1].to_vec()),
        ("followed by more", [&good[..], &[0]].concat()),
        ("counting past its end", u32::MAX.to_le_bytes().to_vec()),
    ];
    let edited = |edit: &dyn Fn(&mut Imported)| {
        let mut imported = imported.clone();
        edit(&mut imported);
        encode(&imported, &images)
    };
    cases.push((
        "a part before its parent",
        edited(&|imported| imported.parts[0].parent = Some(1)),
    ));
    cases.push((
        "a part drawing what it hasn't",
        edited(&|imported| imported.parts[1].primitive = Some(2)),
    ));
    // Cases glTF's reader refuses too. What they edit reaches the world as a node's.
    cases.push((
        "a part turned by a rotation that isn't a unit",
        edited(&|imported| {
            imported.parts[0].transform.rotation = Quat::from_xyzw(0.0, 0.0, 0.0, 2.0);
        }),
    ));
    cases.push((
        "a part moved by a NaN",
        edited(&|imported| imported.parts[1].transform.translation.x = f64::from(f32::NAN)),
    ));
    cases.push((
        "a part scaled infinitely",
        edited(&|imported| imported.parts[1].transform.scale.y = f32::INFINITY),
    ));
    cases.push((
        "a light of a negative intensity",
        edited(&|imported| {
            imported.parts[0].light.as_mut().expect("a light").intensity = -1.0;
        }),
    ));
    cases.push((
        "a light of a negative radius",
        edited(&|imported| {
            imported.parts[0].light.as_mut().expect("a light").radius = -0.01;
        }),
    ));
    cases.push((
        "a spot's cone past a quarter turn",
        edited(&|imported| {
            imported.parts[0]
                .light
                .as_mut()
                .expect("a light")
                .outer_cone = 2.0;
        }),
    ));
    cases.push((
        "a material of an infinite color",
        edited(&|imported| imported.primitives[0].material.base_color[0] = f32::INFINITY),
    ));
    cases.push((
        "a material of a NaN glossiness",
        edited(&|imported| {
            imported.primitives[1].material.workflow = Workflow::SpecularGlossiness {
                specular: Vec3::ONE,
                glossiness: f32::NAN,
            };
        }),
    ));
    let mesh = |edit: fn(&mut ModelMesh)| {
        move |imported: &mut Imported| {
            edit(imported.primitives[0].mesh.as_mut().expect("a mesh"));
        }
    };
    cases.push((
        "an index past its vertices",
        edited(&mesh(|mesh| mesh.indices[8] = 4)),
    ));
    cases.push((
        "indices that aren't whole triangles",
        edited(&mesh(|mesh| {
            mesh.indices.pop();
            mesh.lods.levels.pop();
            mesh.meshlets.levels.pop();
        })),
    ));
    cases.push((
        "a level past its indices",
        edited(&mesh(|mesh| mesh.lods.levels[1].start = 7)),
    ));
    cases.push((
        "a level of no triangles",
        edited(&mesh(|mesh| mesh.lods.levels[1].count = 0)),
    ));
    cases.push((
        "an error that shrinks",
        edited(&mesh(|mesh| mesh.lods.levels[0].error = 1.0)),
    ));
    cases.push((
        "an error that isn't finite",
        edited(&mesh(|mesh| mesh.lods.levels[1].error = f32::NAN)),
    ));
    cases.push((
        "a meshlet's vertex past the mesh's",
        edited(&mesh(|mesh| mesh.meshlets.vertices[3] = 4)),
    ));
    cases.push((
        "a meshlet's corner past its vertices",
        edited(&mesh(|mesh| mesh.meshlets.triangles[9] = 3)),
    ));
    cases.push((
        "a meshlet past its triangles",
        edited(&mesh(|mesh| mesh.meshlets.meshlets[1].triangle_count = 2)),
    ));
    cases.push(("a step of 0", edited(&mesh(|mesh| mesh.packing.step = 0.0))));
    // The skinned part's mesh, skinned and without meshlets (skinning leaves none). Moved by the
    // skin's two joints, it reads. Moved by a third, it's refused, like glTF's reader would do.
    let skinned = |joint| {
        move |imported: &mut Imported| {
            imported.parts[1].skin = Some(0);
            let mesh = imported.primitives[0].mesh.as_mut().expect("a mesh");
            mesh.meshlets = Meshlets::default();
            let moved = SkinVertex::new([0, 1, joint, 0], [0.5, 0.25, 0.25, 0.0]);
            mesh.skin = vec![moved; mesh.vertices.len()];
        }
    };
    let read = decode("m", Path::new("m.glb"), &edited(&skinned(1)));
    assert_eq!(read.expect("moved by its skin's joints").primitives[0], {
        let mut imported = imported.clone();
        skinned(1)(&mut imported);
        imported.primitives[0].clone()
    });
    cases.push((
        "a skinned part whose primitive has no skin weights",
        edited(&|imported| imported.parts[1].skin = Some(0)),
    ));
    cases.push((
        "a vertex moved by a joint past its skin's",
        edited(&skinned(2)),
    ));
    cases.push((
        "a clip of negative duration",
        edited(&|imported| imported.clips[0].duration = -0.5),
    ));
    cases.push((
        "a clip of NaN duration",
        edited(&|imported| imported.clips[0].duration = f32::NAN),
    ));
    cases.push((
        "a clip with a zero rotation keyframe",
        edited(&|imported| {
            // Cubic spline: index 1 (floats 4..8) is the first rotation value keyframe.
            imported.clips[0].channels[0].values[4..8].copy_from_slice(&[0.0; 4]);
        }),
    ));
    cases.push((
        "a clip with a non-unit linear rotation keyframe",
        edited(&|imported| {
            imported.clips[0].channels.push(Channel {
                part: 1,
                path: Moved::Rotation,
                interpolation: Interpolation::Linear,
                times: vec![0.0],
                values: vec![0.0, 0.0, 0.0, 2.0],
            });
        }),
    ));
    cases.push((
        "a material with a clearcoat rougher than 1",
        edited(&|imported| {
            let coat = imported.primitives[0].material.clearcoat.as_mut();
            coat.expect("a clearcoat").roughness = 1.5;
        }),
    ));
    cases.push((
        "a material with a sheen past 1",
        edited(&|imported| {
            let sheen = imported.primitives[0].material.sheen.as_mut();
            sheen.expect("a sheen").color[1] = 1.5;
        }),
    ));
    cases.push((
        "a material that lets more light through than there is",
        edited(&|imported| {
            let through = imported.primitives[0].material.translucency.as_mut();
            through.expect("some let through").factor = 1.5;
        }),
    ));
    cases.push((
        "a material with a specular color below 0",
        edited(&|imported| imported.primitives[0].material.specular_color[1] = -0.5),
    ));
    cases.push((
        "a material with ior below 1",
        edited(&|imported| imported.primitives[0].material.ior = 0.5),
    ));
    cases.push((
        "a material with transmission above 1",
        edited(&|imported| imported.primitives[0].material.transmission = 1.5),
    ));
    cases.push((
        "a material with negative specular",
        edited(&|imported| imported.primitives[0].material.specular = -0.1),
    ));
    cases.push((
        "a material with negative alpha cutoff",
        edited(&|imported| {
            imported.primitives[0].material.alpha = AlphaMode::Mask { cutoff: -0.01 };
        }),
    ));
    cases.push((
        "a material with attenuation color outside 0 to 1",
        edited(&|imported| {
            imported.primitives[0]
                .material
                .volume
                .as_mut()
                .expect("volume")
                .attenuation_color = Vec3::new(1.5, 0.5, 0.5);
        }),
    ));
    cases.push((
        "a material sampling what it hasn't",
        edited(&|imported| {
            let material = &mut imported.primitives[0].material;
            material.textures[0] = material.textures[2].map(|texture| Sampling {
                image: 2,
                ..texture
            });
        }),
    ));
    let mut image = images.clone();
    image[0][0] ^= 1;
    cases.push(("an image that isn't KTX2", encode(&imported, &image)));
    // The normal map's BC5 where its colors' BC7 go.
    let mut swapped = imported.clone();
    swapped.images.swap(0, 1);
    let swapped_images = [images[1].clone(), images[0].clone()];
    cases.push((
        "an image compressed as other than its materials sample it",
        encode(&swapped, &swapped_images),
    ));
    cases.push((
        "a light of a kind it hasn't",
        edited(&|imported| {
            let light = imported.parts[0].light.as_mut().expect("a light");
            light.kind = LightKind::Point;
        })
        .into_iter()
        .enumerate()
        .map(|(i, byte)| {
            // The light's kind is the byte after the first part's name, transform and three
            // indices. Those come after the ignored's count and string and the parts' count.
            let at = 4 + 4 + "1 camera".len() + 4 + 4 + "lamp".len() + 40 + 12;
            if i == at { 9 } else { byte }
        })
        .collect(),
    ));
    for (case, bytes) in cases {
        let error = decode("m", Path::new("m.glb"), &bytes).expect_err(case);
        assert_eq!(error.code(), "asset.bad_model", "{case}");
        assert!(error.to_string().contains("\"m\""), "{case}: {error}");
        if case == "a light of a kind it hasn't" {
            let kind = error.to_string().contains("has a light of kind 9");
            assert!(kind, "{case}: {error}");
        }
        if case == "a vertex moved by a joint past its skin's" {
            let past = "has primitive 0 moved by joint 2, past the 2 of skin 0, which skins it";
            assert!(error.to_string().contains(past), "{case}: {error}");
        }
    }
}

/// Memory budget is enforced on every decoded section, including zero-image models with huge
/// `ignored` counts.
#[test]
fn cooked_decode_enforces_memory_budget_without_images() {
    let imported = Imported {
        ignored: vec![String::new(); 1_000],
        ..Imported::default()
    };
    let bytes = encode(&imported, &[]);
    // Input is ~4 KiB, while `Vec<String>` alone needs 24 KiB on 64-bit targets.
    let too_small = (bytes.len() + 1_000 * size_of::<String>() - 1) as u64;
    let error = decode_within("bomb", Path::new("bomb.glb"), &bytes, too_small)
        .expect_err("exceeds budget");
    assert_eq!(error.code(), "asset.bad_model");
    let exact = (bytes.len() + 1_000 * size_of::<String>()) as u64;
    let read = decode_within("bomb", Path::new("bomb.glb"), &bytes, exact).expect("fits budget");
    assert_eq!(read.ignored.len(), 1_000);
}
