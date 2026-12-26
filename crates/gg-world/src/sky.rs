//! Skies: what a world's [`Environment`](crate::Environment) shows behind the world and lights it
//! by. A sky is an image, or an atmosphere made from the world's sun.
//!
//! It also mirrors `gg-renderer`'s atmosphere for reflection.

use gg_core::math::Vec3;
use gg_renderer::{Atmosphere, Texture};

use crate::Reflect;

/// What the view shows behind the world in place of the clear color.
///
/// The sky also lights the world's models from all around, through the split sum. An
/// [`Environment`](crate::Environment) holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub enum Sky {
    /// The view's clear color shows, and nothing lights the world from all around.
    #[default]
    ClearColor,
    /// An equirectangular HDR image (like a Radiance `.hdr`), scaled by the environment's sky
    /// luminance.
    ///
    /// Its middle column faces +X, a quarter across faces -Z, and its top row is up. That matches
    /// Khronos's glTF Sample Viewer and three.js.
    ///
    /// The image's sun is found by contrast with the sky round it. The sun lights as a directional
    /// light, from where the sky shows it and as bright as the sky shows it. The world's
    /// directional lights give way to it. It casts shadows as far as the brightest of them would.
    /// The sky's light leaves the sun out. A sky without a sun, like an overcast one, lights by all
    /// of itself, and directional lights light as they are.
    Image(Texture),
    /// Hillaire's atmosphere, made from the world's brightest shining directional light, the sun.
    ///
    /// The sun's disk is drawn where the sun shines from. It is red and dim as the sun sets, and
    /// gone at night, when the sky is dark too. The sun's intensity is taken as outside the
    /// atmosphere, and the air dims its light on the way to the viewer. Lit things and particles are
    /// hazed by distance, taking a world unit as a meter.
    Atmosphere(Atmosphere),
}

/// Earth's atmosphere, which gives the fields' defaults.
const EARTH: Atmosphere = Atmosphere::EARTH;

/// Hillaire's atmosphere ("A Scalable and Production Ready Sky and Atmosphere Rendering Technique",
/// EGSR 2020), Earth's by default.
///
/// It models Rayleigh and Mie scattering and ozone absorption over an Earth-radius planet (6,360
/// km) up to 100 km above the ground, as in the paper. Scattering and absorption are in millionths
/// per meter.
#[derive(Reflect)]
#[reflect(remote = Atmosphere)]
struct AtmosphereMirror {
    /// Rayleigh scattering at the ground per color, thinning over a scale height of 8 km.
    ///
    /// It makes the sky blue and sunsets red. Earth: (5.802, 13.558, 33.1).
    #[reflect(min = 0.0, default = EARTH.rayleigh)]
    rayleigh: Vec3,
    /// Mie (haze) scattering at the ground, thinning over a scale height of 1.2 km.
    ///
    /// It whitens the sky round the sun and toward the horizon. Earth: 3.996.
    #[reflect(min = 0.0, default = EARTH.mie)]
    mie: f32,
    /// Haze absorption, in the same units. Earth: 0.444.
    #[reflect(min = 0.0, default = EARTH.mie_absorption)]
    mie_absorption: f32,
    /// Haze scattering direction by Henyey-Greenstein: -1 all back, 1 all onward. 0.8 is a glow
    /// round the sun.
    #[reflect(min = -0.99, max = 0.99, default = EARTH.mie_anisotropy)]
    mie_anisotropy: f32,
    /// Ozone absorption per color, densest 25 km up and zero 15 km above and below that.
    ///
    /// It keeps twilight skies blue. Earth: (0.650, 1.881, 0.085).
    #[reflect(min = 0.0, default = EARTH.ozone)]
    ozone: Vec3,
    /// Ground albedo. It shows below the horizon and lights the air from below.
    #[reflect(color, default = EARTH.ground_albedo)]
    ground_albedo: Vec3,
    /// The world origin's height above the ground, in meters.
    ///
    /// The viewer's height is this plus the viewer's Y. It is kept 10 m above the ground
    /// and below the atmosphere's top.
    altitude: f32,
    /// The angle the sun's disk spans: 0.5357°.
    #[reflect(degrees, min = 0.0, default = EARTH.sun_size)]
    sun_size: f32,
}
