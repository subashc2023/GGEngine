//! Potted plants on a garden wall and vines from a pergola, the sun behind them.

use gg_engine::math::{DVec3, dvec2, dvec3};

use super::glb::{Material, Model, srgb};
use super::leaves;
use super::mesh::{Mesh, path};
use super::props::{earth, hedge, hedge_green, oak_wood, pot, terracotta};
use super::window::paint;

/// The wall's top, on which the pots stand, and how deep it is.
const TOP: f64 = 0.92;
const DEEP: f64 = 0.36;

/// How long each length of the hedge behind them is.
const HEDGE: f64 = 4.6;

pub(super) const MODELS: super::views::Models = &[("terrace", terrace), ("plants", plants)];

fn terrace() -> Model {
    let mut model = Model::default();
    let clay = Material {
        normals: Some(("plaster", 1.0)),
        ..paint("Garden wall", 0xc9ab86, 0.88)
    };
    let wall = Mesh::block(dvec3(14.0, TOP - 0.05, DEEP), 0.012, 1);
    model.add(&clay, wall.texels(2.0, dvec2(0.0, 0.0)));
    let stone = Material {
        colors: Some("stone"),
        ..Material::new("Coping", srgb(0xb7a78e), 0.75)
    };
    for piece in 0..9 {
        let x = 0.9 * (f64::from(piece) - 4.0);
        let cap = Mesh::block(dvec3(0.894, 0.05, DEEP + 0.07), 0.01, 1);
        let cap = cap.texels(1.4, dvec2(0.3 * f64::from(piece), 0.2));
        model.add(&stone, cap.at(x, TOP - 0.05, 0.0));
    }
    let slabs = Material {
        colors: Some("stone"),
        ..Material::new("Terrace", srgb(0xb9ab93), 0.75)
    };
    let ground = Mesh::plate(dvec2(40.0, 20.0)).texels(3.0, dvec2(0.0, 0.0));
    model.add(&slabs, ground.at(0.0, 0.0, 10.0));
    let lawn = Material::new("Lawn", [0.055, 0.115, 0.025], 0.9);
    model.add(&lawn, Mesh::plate(dvec2(160.0, 80.0)).at(0.0, -0.3, -40.1));
    let [within, leaves] = hedge(HEDGE, 2.6);
    for length in 0..8 {
        let at = [HEDGE * (f64::from(length) - 3.5), -0.3, -13.0];
        model.place(&hedge_green(), at, within.clone());
        model.place(&leaves::material(), at, leaves.clone());
    }
    // The pergola: two beams along, and rafters over them.
    let wood = oak_wood();
    for (y, z) in [(2.16, -0.12), (2.16, 1.9)] {
        let beam = Mesh::block(dvec3(6.0, 0.13, 0.09), 0.006, 1);
        model.add(&wood, beam.texels(1.6, dvec2(z, 0.2)).at(0.0, y, z));
    }
    for rafter in 0..9 {
        let x = 0.62 * (f64::from(rafter) - 4.0);
        let beam = Mesh::block(dvec3(0.055, 0.12, 2.6), 0.005, 1);
        let beam = beam.texels(1.6, dvec2(0.37 * f64::from(rafter), 0.61));
        model.add(&wood, beam.at(x, 2.29, 0.85));
    }
    model
}

fn plants() -> Model {
    let mut model = Model::default();
    let (clay, soil) = (terracotta(), earth());
    let glazed = Material::new("Blue glaze", srgb(0x2c5878), 0.12);
    let gray = Material::new("Gray clay", srgb(0x8b8984), 0.6);
    let (green, stem) = (leaves::material(), leaves::bark());
    let stand = |model: &mut Model, of: &Material, radius: f64, x: f64, z: f64| {
        let [vessel, inside] = pot(radius);
        model.add(of, vessel.at(x, TOP, z));
        model.add(&soil, inside.at(x, TOP, z));
        dvec3(x, TOP + radius * 1.5, z)
    };
    // Broad leaves, a shrub, a tuft and a small herb.
    let foot = stand(&mut model, &gray, 0.125, -0.62, 0.02);
    let [stalks, blades] = leaves::broad(foot, 15, 0.25, 21);
    model.add(&stem, stalks);
    model.add(&green, blades);
    let foot = stand(&mut model, &clay, 0.13, 0.52, -0.01);
    let [stalks, blades] = leaves::shrub(foot, 0.52, 13, 0.085, 23);
    model.add(&stem, stalks);
    model.add(&green, blades);
    let foot = stand(&mut model, &glazed, 0.095, -0.03, 0.03);
    model.add(&green, leaves::tuft(foot, 70, 0.42, 25));
    let foot = stand(&mut model, &clay, 0.07, 0.24, 0.09);
    let [stalks, blades] = leaves::shrub(foot, 0.2, 12, 0.05, 27);
    model.add(&stem, stalks);
    model.add(&green, blades);
    // Vines out of a basket that hangs from the pergola, and others along its beam.
    let basket = dvec3(0.98, 1.72, 0.12);
    let bowl = super::mesh::curve(
        &[[0.0, 0.0], [0.07, 0.012], [0.125, 0.07], [0.145, 0.14]],
        5,
    );
    let rush = Material {
        double_sided: true,
        ..Material::new("Rush", srgb(0x7b5a34), 0.85)
    };
    let hang = |mesh: Mesh| mesh.at(basket.x, basket.y - 0.13, basket.z);
    model.add(&rush, hang(Mesh::turned_from(&bowl, 40)));
    let heap = super::mesh::curve(&[[0.14, 0.115], [0.08, 0.14], [0.0, 0.15]], 4);
    model.add(&soil, hang(Mesh::turned_from(&heap, 24)));
    let cord = Material::new("Cord", srgb(0x8d7a5a), 0.9);
    for side in 0..3 {
        let turn = 2.094_395 * f64::from(side) + 0.4;
        let (sin, cos) = (
            gg_engine::math::libm::sin(turn),
            gg_engine::math::libm::cos(turn),
        );
        let line = [
            basket + dvec3(0.14 * sin, 0.0, 0.14 * cos),
            basket + dvec3(0.07 * sin, 0.24, 0.07 * cos),
            basket + DVec3::Y * 0.44,
        ];
        model.add(&cord, Mesh::tube(&path(&line, 3), |_| 0.0028, 6));
    }
    for vine in 0..13_i64 {
        let turn = 2.399_963 * vine as f64;
        let way = dvec2(
            gg_engine::math::libm::sin(turn),
            gg_engine::math::libm::cos(turn),
        );
        let long = 0.3 + 0.45 * super::texture::chance(vine, 1, 251);
        let from = basket + dvec3(0.09 * way.x, 0.01, 0.09 * way.y);
        let [stalks, blades] = leaves::vine(from, way * 0.12, long, 0.062, 40 + vine);
        model.add(&stem, stalks);
        model.add(&green, blades);
    }
    for vine in 0..14_i64 {
        let x = -1.35 + 0.15 * vine as f64 + 0.1 * super::texture::chance(vine, 2, 257);
        let long = 0.2 + 0.5 * super::texture::chance(vine, 3, 263);
        let from = dvec3(x, 2.28, -0.13);
        let way = dvec2(0.05, if vine % 2 == 0 { 0.1 } else { -0.1 });
        let [stalks, blades] = leaves::vine(from, way, long, 0.07, 60 + vine);
        model.add(&stem, stalks);
        model.add(&green, blades);
    }
    model
}
