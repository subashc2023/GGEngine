//! What a change can do to a picture fails the lab's check: each kind of damage worsens a score that's
//! held, so a color shift, a softer picture, grain or sparks can't land with the lab green.

use gg_core::math::lowbias32;
use gg_lab::show::{Tonemapper, shown};
use gg_lab::surface::Blocks;
use gg_lab::table::{Pair, Row, worse};
use gg_lab::{Image, Surfaces};

const SIZE: [u32; 2] = [640, 360];

fn picture(light: impl Fn(u32, u32) -> [f32; 3]) -> Image {
    let pixels = (0..SIZE[0] * SIZE[1]).map(|at| light(at % SIZE[0], at / SIZE[0]));
    Image {
        size: SIZE,
        pixels: pixels.collect(),
    }
}

/// Random from 0 to 1, by the pixel and what it's for.
fn random(x: u32, y: u32, what: u32) -> f32 {
    lowbias32((y * SIZE[0] + x) ^ (what << 24)) as f32 / u32::MAX as f32
}

/// A red wall over a floor of small tiles, under a sky.
struct View {
    surfaces: Surfaces,
    traced: Image,
}

impl View {
    fn new() -> Self {
        let color = |x: u32, y: u32| match y {
            ..80 => [0.0; 3],
            80..220 => [0.6, 0.25, 0.2],
            _ if (x / 3 + y / 3).is_multiple_of(2) => [0.5, 0.45, 0.3],
            _ => [0.1, 0.12, 0.2],
        };
        let base = picture(color);
        let normal = picture(|_, y| match y {
            ..80 => [0.0; 3],
            80..220 => [0.21, 0.21, 1.0],
            _ => [0.21, 1.0, 0.21],
        });
        // Brighter to the right, but in the sky.
        let traced = picture(|x, y| match y {
            ..80 => [2.0, 2.5, 3.0],
            _ => color(x, y).map(|of| of * (0.5 + x as f32 / SIZE[0] as f32)),
        });
        Self {
            surfaces: Surfaces::of(&base, &normal, &normal).expect("one size"),
            traced,
        }
    }

    /// `realtime`'s scores, `film` being what it showed as it stood still.
    fn scored(&self, realtime: &Image, film: &[Blocks]) -> Row {
        let seen = [realtime, &self.traced].map(|light| shown(light, Tonemapper::Agx));
        let last = film.last().expect("a picture").clone();
        let pair = Pair {
            realtime,
            traced: &self.traced,
            shown: [&seen[0], &seen[1]],
            surfaces: &self.surfaces,
            film,
            far: &[film[0].clone(), last],
            noise: 0.0,
            cycles: None,
        };
        Row::of("yard".to_owned(), &pair).expect("comparable")
    }
}

/// `image` blurred along rows and columns, by weights of 1, 4, 6, 4 and 1: a deviation of a pixel.
fn soft(image: &Image) -> Image {
    let [width, height] = SIZE.map(|side| side as i32);
    let along = |image: &Image, by: [i32; 2]| {
        picture(|x, y| {
            let mut sum = [0.0; 3];
            for (step, weight) in (-2..).zip([1.0, 4.0, 6.0, 4.0, 1.0]) {
                let x = (x as i32 + step * by[0]).clamp(0, width - 1);
                let y = (y as i32 + step * by[1]).clamp(0, height - 1);
                let light = image.pixels[(y * width + x) as usize];
                sum = std::array::from_fn(|at| sum[at] + light[at] * weight / 16.0);
            }
            sum
        })
    };
    along(&along(image, [1, 0]), [0, 1])
}

#[test]
fn each_kind_of_damage_worsens_a_score() {
    let view = View::new();
    // Realtime as it was: a twentieth too bright at the left.
    let light = |x: u32, y: u32| {
        let of = view.traced.pixels[(y * SIZE[0] + x) as usize];
        let off = if y < 80 {
            1.0
        } else {
            1.05 - 0.05 * x as f32 / SIZE[0] as f32
        };
        of.map(|of| of * off)
    };
    let realtime = picture(light);
    let still = vec![Blocks::of(&shown(&realtime, Tonemapper::Agx)); 17];
    let before = view.scored(&realtime, &still);
    assert_eq!(worse(&before, &before), [""; 0]);

    let changed =
        |by: &dyn Fn(u32, u32, [f32; 3]) -> [f32; 3]| picture(|x, y| by(x, y, light(x, y)));
    let gray = |[r, g, b]: [f32; 3]| 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let damaged = [
        (
            "color",
            changed(&|_, _, of| of.map(|one| 0.5 * (one + gray(of)))),
        ),
        (
            "flip",
            changed(&|_, _, of| of.map(|one| 0.5 * (one + gray(of)))),
        ),
        ("flip", soft(&soft(&realtime))),
        (
            "grain",
            changed(&|x, y, of| {
                let noise = 0.1 * (random(x, y, 1) + random(x, y, 2) - 1.0);
                of.map(|one| one * (1.0 + noise))
            }),
        ),
        (
            "sparks",
            changed(&|x, y, of| match random(x, y, 3) {
                ..0.0005 => of.map(|one| one * 20.0),
                _ => of,
            }),
        ),
        (
            "patches",
            changed(&|x, y, of| {
                let brighter = (x / 48 + y / 48).is_multiple_of(2);
                of.map(|one| one * if brighter { 1.04 } else { 0.96 })
            }),
        ),
        (
            "p90",
            changed(&|x, y, of| match (x, y) {
                (300..420, 120..320) => of.map(|one| one * 0.6),
                _ => of,
            }),
        ),
    ];
    for (score, picture) in &damaged {
        let told = worse(&before, &view.scored(picture, &still));
        let named = format!("yard: {score} went from");
        assert!(
            told.iter().any(|told| told.starts_with(&named)),
            "{score}: {told:?}"
        );
    }

    // One frame of 17 a fifth brighter over a quarter of the wall.
    let mut film = still.clone();
    let flash = changed(&|x, y, of| match (x, y) {
        (..160, 80..220) => of.map(|one| one * 1.2),
        _ => of,
    });
    film[8] = Blocks::of(&shown(&flash, Tonemapper::Agx));
    let told = worse(&before, &view.scored(&realtime, &film));
    assert!(
        told.iter().any(|told| told.starts_with("yard: flash went")),
        "{told:?}"
    );
}
