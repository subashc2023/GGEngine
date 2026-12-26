//! The render lab's views: what each is named, exposed at and made of.

use gg_engine::math::libm;

use super::glb::{Material, Model, srgb};
use super::*;

/// Models that are placed more than once, in one view or several, each named by what it holds, at
/// the exposure of the street, whose lamps and windows glow.
pub(super) fn shared() -> Vec<(&'static str, Model)> {
    let mut chair = Model::default();
    let [frame, cushion] = props::chair();
    chair.add(&props::oak_wood(), frame);
    chair.add(&Material::new("Red wool", srgb(0x8c3a2e), 0.9), cushion);
    let mut table = Model::default();
    table.add(&props::oak_wood(), props::round_table());
    let mut shared = vec![
        ("chair", chair),
        ("round_table", table),
        ("potted_shrub", props::potted_shrub()),
        ("street_lamp", street::lamp()),
        ("car_wheel", car::wheel()),
    ];
    shared.extend(street::houses());
    shared
}

/// Models, each by what it holds and what makes it.
pub(super) type Models = &'static [(&'static str, fn() -> Model)];

/// A view: its name in files, the exposure its models' emission shows as written at, which the
/// scene's Environment has or gives the luminance for, and its models, each named by what it holds.
pub(super) struct Shown {
    pub(super) stem: &'static str,
    pub(super) exposure: f64,
    pub(super) models: Models,
}

/// The street's exposure.
pub(super) const NIGHT: f64 = 4.0;

/// What a view of `exposure` multiplies light by: `Environment::light_scale`'s.
pub(super) fn scale(exposure: f64) -> f64 {
    1.0 / (1.2 * libm::exp2(exposure))
}

/// Views of a place of [`VIEWS`], up close, where a wall's grain and patches show most.
pub(super) const CLOSE: [Shown; 2] = [LAMP_ROOM, LAMP_ROOM];

const LAMP_ROOM: Shown = Shown {
    stem: "lamp_room",
    exposure: 4.0,
    models: lamps::MODELS,
};

pub(super) const VIEWS: [Shown; 12] = [
    Shown {
        stem: "courtyard",
        exposure: 13.4,
        models: courtyard::MODELS,
    },
    Shown {
        stem: "window_room",
        exposure: 10.0,
        models: window::MODELS,
    },
    LAMP_ROOM,
    Shown {
        stem: "street",
        exposure: NIGHT,
        models: street::MODELS,
    },
    Shown {
        stem: "hall",
        exposure: 11.0,
        models: hall::MODELS,
    },
    Shown {
        stem: "metals",
        exposure: 14.3,
        models: metals::MODELS,
    },
    Shown {
        stem: "car_paint",
        exposure: 14.1,
        models: car::MODELS,
    },
    Shown {
        stem: "cloth",
        exposure: 8.1,
        models: cloth::MODELS,
    },
    Shown {
        stem: "skin",
        exposure: 12.6,
        models: bust::MODELS,
    },
    Shown {
        stem: "foliage",
        exposure: 13.6,
        models: foliage::MODELS,
    },
    Shown {
        stem: "glass",
        exposure: 12.2,
        models: glass::MODELS,
    },
    Shown {
        stem: "emitters",
        exposure: 6.0,
        models: emitters::MODELS,
    },
];
