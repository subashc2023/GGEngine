//! Shared settings and pixel reads for the baker's GPU tests.

use gg_engine::cook::{Bake, Baked};
use gg_engine::math::{Vec3, to_radians};

/// The built-in oblique look as a bake, in one direction.
pub fn oblique() -> Bake {
    look("oblique")
}

/// The built-in look `name`'s camera as a bake, in one direction, without its studio.
pub fn look(name: &str) -> Bake {
    let (_, look) = gg_api::Look::BUILT_IN
        .into_iter()
        .find(|(built_in, _)| *built_in == name)
        .expect("a built-in look");
    Bake {
        directions: 1,
        pitch: to_radians(look.pitch),
        yaw: to_radians(look.yaw),
        y_scale: look.y_scale(),
        pixels_per_metre: Some(look.pixels_per_metre),
        light: Some(Vec3::from(look.light)),
        front: to_radians(look.front),
        ..Bake::default()
    }
}

pub fn pixel(baked: &Baked, sheet: &[u8], x: u32, y: u32) -> [u8; 4] {
    assert!(
        x < baked.size[0] && y < baked.size[1],
        "({x}, {y}) outside {:?}",
        baked.size
    );
    let at = ((y * baked.size[0] + x) * 4) as usize;
    sheet[at..at + 4].try_into().expect("a pixel")
}
