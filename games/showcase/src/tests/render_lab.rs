//! The render lab's models, made here in code, and its views: a hard case of photoreal rendering
//! each, for the realtime raster to be compared with paths traced.
//!
//! - Every shape, material and small texture is written from [`render_lab`](self)'s files, in
//!   meters, candela and lux, so nothing is fetched and each material's numbers are in the source.
//! - Lights, cameras and environments are the scene's and its prefabs', `scenes/render_lab.ron` and
//!   `scenery/render_lab_*.prefab`, for tools to edit.

mod bust;
mod car;
mod cloth;
mod courtyard;
mod emitters;
mod foliage;
mod glass;
mod glb;
mod hall;
mod lamps;
mod leaves;
mod mesh;
mod metals;
mod props;
mod sculpt;
mod street;
mod texture;
mod views;
mod window;

use std::collections::BTreeMap;
use std::fs;
use std::thread;

use gg_engine::math::DVec3;
use gg_engine::{Antialiasing, Camera, Environment, ModelRoot, PrefabRoot, Tonemapper};

use super::{dir, loaded};
use crate::Command;
use crate::components::{Scenery, View};
use crate::systems::apply;
use glb::{Glass, Model, Texture};
use views::{CLOSE, NIGHT, VIEWS};

/// The render lab's files are what its code makes, byte for byte: each texture, then each model at
/// the exposure of the view it glows in. `GG_UPDATE_REFERENCES=1` writes them again.
///
/// - No other file is in their folder, except their ID files.
/// - Nothing is whiter than fresh snow or blacker than coal: no opaque material that isn't metal
///   reflects more than 85% in any color, or less than 4% in its brightest, where its texture is
///   brightest.
#[test]
fn the_render_labs_models_are_what_its_code_makes() {
    let update = std::env::var_os("GG_UPDATE_REFERENCES").is_some_and(|value| value == "1");
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let textures: Vec<(&str, Texture)> = thread::scope(|scope| {
        let made = texture::ALL.map(|(name, make)| scope.spawn(move || (name, make())));
        made.map(|made| made.join().expect("made")).into()
    });
    let brightest: BTreeMap<&str, DVec3> = (textures.iter())
        .map(|(name, texture)| (*name, texture.brightest()))
        .collect();
    for (name, texture) in &textures {
        files.insert(format!("{name}.png"), texture.png());
    }
    let brightest = &brightest;
    let glb = |name: String, model: &Model, exposure: f64| {
        for (of, _, mesh) in model.parts() {
            let material = &model.materials[of];
            let texel = material.colors.map_or(DVec3::ONE, |name| brightest[name]);
            let tints = mesh
                .vertices
                .iter()
                .map(|corner| corner.tint * material.color * texel);
            let most = tints
                .reduce(|a, b| a.max(b))
                .expect("a corner")
                .max_element();
            let plain = material.metallic == 0.0 && material.glass == Glass::No;
            assert!(
                !plain || (0.04..=0.85).contains(&most),
                "{name}'s {} reflects {most}",
                material.name
            );
        }
        (name, model.glb(views::scale(exposure)))
    };
    thread::scope(|scope| {
        let shared = scope.spawn(|| -> Vec<(String, Vec<u8>)> {
            let models = views::shared().into_iter();
            models
                .map(|(name, model)| glb(format!("{name}.glb"), &model, NIGHT))
                .collect()
        });
        let views = VIEWS.iter().flat_map(|view| {
            (view.models.iter()).map(move |(name, make)| {
                scope.spawn(move || {
                    let name = format!("{}_{name}.glb", view.stem);
                    vec![glb(name, &make(), view.exposure)]
                })
            })
        });
        let views: Vec<_> = views.collect();
        for made in views.into_iter().chain([shared]) {
            files.extend(made.join().expect("made"));
        }
    });
    let folder = dir().join("models/render_lab");
    for (name, made) in &files {
        let path = folder.join(name);
        if update {
            fs::write(&path, made).expect("the file written");
        }
        assert!(
            fs::read(&path).unwrap_or_default() == *made,
            "{} isn't its code's: `GG_UPDATE_REFERENCES=1 cargo test -p showcase render_lab` writes \
             it again",
            path.display()
        );
    }
    for entry in fs::read_dir(&folder).expect("the models' folder") {
        let name = entry.expect("an entry").file_name();
        let name = name.to_str().expect("a name");
        let of = name.strip_suffix(".meta").unwrap_or(name);
        assert!(files.contains_key(of), "no code makes {name}");
    }
}

/// Each of the render lab's views shows its own models, as the raster and the paths can be compared
/// in.
///
/// - A pick of a view puts its place in the world alone, and with it each model the code makes for
///   the view. Its prefab saves to its own bytes.
/// - Its exposure is fixed. An emission of 1 gives off what its models' was written for, which is
///   what shows white at their exposure.
/// - It has bounce light, ambient occlusion and ray-traced reflections, and nothing that a view of
///   paths traced leaves out: no grade, blur or lens.
#[test]
fn the_render_labs_views_show_what_its_code_makes() {
    let (mut cx, _showcase) = loaded();
    let scene = dir().join("scenes/render_lab.ron");
    let loads = cx.load_scene_file(&scene);
    loads.unwrap_or_else(|error| panic!("{}: {error:#}", scene.display()));
    assert_eq!(
        cx.world().query::<&View>().count(),
        VIEWS.len() + CLOSE.len(),
        "a view each"
    );
    // Where each place's prefab loads alone.
    let (mut alone, _showcase) = loaded();
    for (order, shown) in (1..).zip(VIEWS.iter().chain(&CLOSE)) {
        let stem = shown.stem;
        apply(cx.world_mut(), &Command::View { order });
        let world = cx.world();
        let views = world.query::<(&Camera, &View, &Scenery, &Environment)>();
        let primary: Vec<_> = views.filter(|(camera, ..)| camera.primary).collect();
        let &[(_, view, scenery, environment)] = primary.as_slice() else {
            panic!("{stem}: one primary view, not {}", primary.len());
        };
        assert_eq!(view.order, order, "{stem}: the view picked");
        let white = 1.0 / environment.light_scale();
        let emitted = f64::from(environment.emission_luminance.unwrap_or(white));
        assert!(
            (emitted * views::scale(shown.exposure) - 1.0).abs() < 1e-3,
            "{stem}: an emission of 1 gives off {emitted} cd/m², and its emitters are for {}",
            1.0 / views::scale(shown.exposure)
        );
        assert_eq!(environment.auto_exposure, None, "{stem}");
        assert_eq!(environment.antialiasing, Antialiasing::Taa, "{stem}");
        assert_eq!(environment.tonemapper, Tonemapper::Agx, "{stem}");
        assert!(environment.ambient_occlusion.is_some(), "{stem}");
        assert!(environment.bounce_light.is_some(), "{stem}");
        let traced = environment.reflections.map(|of| of.ray_traced);
        assert_eq!(traced, Some(true), "{stem}");
        let plain = Environment::default();
        assert_eq!(environment.color_grading, plain.color_grading, "{stem}");
        assert_eq!(environment.lens, plain.lens, "{stem}");
        assert!(environment.fog.is_none() && environment.depth_of_field.is_none());

        let assets = world.assets();
        let roots: Vec<_> = world.query::<&PrefabRoot>().map(|root| root.0).collect();
        assert_eq!(roots, [scenery.prefab.expect("its place")], "{stem}: alone");
        let place = format!("scenery/render_lab_{stem}.prefab");
        assert_eq!(assets.prefab_path(roots[0]), place);
        let models: Vec<&str> = (world.query::<&ModelRoot>())
            .map(|root| assets.model_path(root.0))
            .collect();
        for (name, _) in shown.models {
            let path = format!("models/render_lab/{stem}_{name}.glb");
            assert!(models.contains(&path.as_str()), "{stem}: no {path}");
        }
        for path in models {
            let own = path.starts_with(&format!("models/render_lab/{stem}_"));
            let shared = path.strip_prefix("models/render_lab/");
            let shared =
                shared.is_some_and(|name| !VIEWS.iter().any(|of| name.starts_with(of.stem)));
            assert!(own || shared, "{stem}: {path} is another view's");
        }

        let path = dir().join(&place);
        let text = fs::read_to_string(&path).expect("the prefab");
        alone.world_mut().clear();
        alone.add_prefab(stem, &path).expect("added");
        let roots = alone
            .world_mut()
            .load_scene(&text)
            .expect("the place loads");
        let saved = alone.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{place}");
    }
}
