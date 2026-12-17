//! Looks: the camera every sprite of a game is drawn from (ARCHITECTURE.md's Art).
//!
//! A look is a project's `looks/<name>.ron`, or one of [`Look::BUILT_IN`]'s. The baker draws
//! sheets from it and a game's camera shows them through it, so a sprite lands on the pixels its
//! model would.
//!
//! Axes are the world's: the ground is XY, +Z up, metres. Screen pixels run right and down.

use std::{f32::consts::PI, fs, path::Path};

use libm::{cosf, sinf};

use serde::{Deserialize, Serialize};

use crate::Failure;
use crate::codes;

/// A look's camera, as its file gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Look {
    /// Degrees the camera looks down from level, above 0 and at most 90, which is straight down.
    pub pitch: f32,
    /// Degrees the camera is turned counter-clockwise about +Z. At 0 it looks along +Y, so the
    /// ground's north is up on screen.
    pub yaw: f32,
    /// Whether screen y is stretched by 1 / sin(pitch), so a metre of ground is as deep on screen
    /// as it is wide. Needs a pitch of at least 10°.
    ///
    /// At pitch 45° a metre of height is then as tall as a metre of ground is deep: Factorio's
    /// view, where screen y is −(y + z).
    pub square: bool,
    /// Screen pixels a metre across, along the camera's right.
    pub pixels_per_metre: f32,
    /// How many directions a turning sprite is drawn in, its rows counter-clockwise from +X.
    pub directions: u32,
    /// Toward the key light, in the view's axes: x right, y up, z toward the viewer. Unit length.
    ///
    /// Baked shadows fall from it, and a lit sprite's preview is lit by it.
    pub light: [f32; 3],
}

/// The key light every built-in look shares: above-left, in front.
const LIGHT: [f32; 3] = [-0.481_919, 0.700_973, 0.525_73];

impl Look {
    /// The looks every project has, by name, unless its own `looks` folder has one of that name.
    pub const BUILT_IN: [(&str, Self); 2] = [
        (
            // Isometric: 2:1 diamonds, as the engine's bake has by default.
            "iso",
            Self {
                pitch: 30.0,
                yaw: 45.0,
                square: false,
                pixels_per_metre: 128.0,
                directions: 8,
                light: LIGHT,
            },
        ),
        (
            // Top-down, a tile 64 pixels a side and height drawn at full size.
            "oblique",
            Self {
                pitch: 45.0,
                yaw: 0.0,
                square: true,
                pixels_per_metre: 64.0,
                directions: 4,
                light: LIGHT,
            },
        ),
    ];

    /// The folder of a project's own looks, inside its asset root.
    pub const FOLDER: &str = "looks";

    /// The look named `name`: the asset root's `looks/<name>.ron`, else the built-in one.
    ///
    /// # Errors
    ///
    /// - `look.bad`: `name` isn't a plain file name, or the root's file fails [`read`](Self::read).
    /// - `look.missing`: neither has it. The message names the built-in looks.
    /// - `look.read`: the root's file can't be read.
    pub fn find(assets: &Path, name: &str) -> Result<Self, Failure> {
        if !is_name(name) {
            return Err(Failure::new(
                codes::LOOK_BAD,
                format!("look name {name:?} isn't a plain file name"),
            ));
        }
        let path = assets.join(Self::FOLDER).join(format!("{name}.ron"));
        if path.is_file() {
            return Self::read(&path);
        }
        if let Some((_, look)) = Self::BUILT_IN
            .iter()
            .find(|(built_in, _)| *built_in == name)
        {
            return Ok(look.clone());
        }
        let known: Vec<_> = Self::BUILT_IN.iter().map(|(name, _)| *name).collect();
        let message = format!(
            "no look {name:?}: no {} and none built in, which are {}",
            path.display(),
            known.join(", ")
        );
        Err(Failure::new(codes::LOOK_MISSING, message))
    }

    /// Reads a look's file, and checks it like [`check`](Self::check).
    ///
    /// # Errors
    ///
    /// - `look.read`: the file can't be read.
    /// - `look.bad`: its text isn't a look's, or `check` fails. The message starts with the path.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let text = fs::read_to_string(path).map_err(|error| {
            let message = format!("can't read the look {}: {error}", path.display());
            Failure::new(codes::LOOK_READ, message)
        })?;
        Self::parse(&text).map_err(|failure| {
            Failure::new(
                failure.code,
                format!("{}: {}", path.display(), failure.message),
            )
        })
    }

    /// Reads a look's text, and checks it like [`check`](Self::check).
    ///
    /// # Errors
    ///
    /// - `look.bad`: the text isn't a look's, such as one with an unknown field, or `check` fails.
    ///   The message starts with the line and column where ron stopped.
    pub fn parse(text: &str) -> Result<Self, Failure> {
        let look: Self = ron::from_str(text).map_err(|error| {
            let at = error.span.end;
            Failure::new(
                codes::LOOK_BAD,
                format!("{}:{}: {}", at.line, at.col, error.code),
            )
        })?;
        look.check()?;
        Ok(look)
    }

    /// Checks the fields' ranges.
    ///
    /// # Errors
    ///
    /// - `look.bad`, naming the field: a pitch outside (0, 90], below 10 when `square`; a yaw
    ///   that isn't finite; pixels per metre that aren't above 0 and finite; no directions; a
    ///   light that isn't of unit length, within 0.001.
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::LOOK_BAD, message));
        if !(self.pitch > 0.0 && self.pitch <= 90.0) {
            return bad(format!(
                "pitch {} isn't above 0° and at most 90°",
                self.pitch
            ));
        }
        if self.square && self.pitch < 10.0 {
            return bad(format!(
                "pitch {} is below 10°, too flat for `square`",
                self.pitch
            ));
        }
        if !self.yaw.is_finite() {
            return bad(format!("yaw {} isn't finite", self.yaw));
        }
        if !(self.pixels_per_metre > 0.0 && self.pixels_per_metre.is_finite()) {
            return bad(format!(
                "pixels_per_metre {} isn't above 0",
                self.pixels_per_metre
            ));
        }
        if self.directions == 0 {
            return bad("directions is 0".to_owned());
        }
        let length = dot(self.light, self.light).sqrt();
        if (length - 1.0).abs() > 0.001 {
            return bad(format!("light {:?} has length {length}, not 1", self.light));
        }
        Ok(())
    }

    /// The camera's right, in world axes.
    pub fn right(&self) -> [f32; 3] {
        let yaw = radians(self.yaw);
        [cosf(yaw), sinf(yaw), 0.0]
    }

    /// The camera's up, in world axes: up the screen.
    pub fn up(&self) -> [f32; 3] {
        let (pitch, yaw) = (radians(self.pitch), radians(self.yaw));
        [
            -sinf(pitch) * sinf(yaw),
            sinf(pitch) * cosf(yaw),
            cosf(pitch),
        ]
    }

    /// Toward the camera, in world axes.
    pub fn back(&self) -> [f32; 3] {
        let (pitch, yaw) = (radians(self.pitch), radians(self.yaw));
        [
            cosf(pitch) * sinf(yaw),
            -cosf(pitch) * cosf(yaw),
            sinf(pitch),
        ]
    }

    /// What screen y is stretched by: 1 / sin(pitch) when [`square`](Self::square), else 1.
    pub fn y_scale(&self) -> f32 {
        if self.square {
            1.0 / sinf(radians(self.pitch))
        } else {
            1.0
        }
    }

    /// Where world point `point` lands on screen, in pixels from the origin's: x right, y down.
    pub fn screen(&self, point: [f32; 3]) -> [f32; 2] {
        let pixels = self.pixels_per_metre;
        [
            dot(point, self.right()) * pixels,
            -dot(point, self.up()) * pixels * self.y_scale(),
        ]
    }

    /// The camera's rotation as a quaternion, x, y, z, w: from looking down −Z with +Y up, tipped
    /// up by 90° − pitch about X, then turned by yaw about Z.
    pub fn rotation(&self) -> [f32; 4] {
        let tip = radians(90.0 - self.pitch) / 2.0;
        let turn = radians(self.yaw) / 2.0;
        [
            cosf(turn) * sinf(tip),
            sinf(turn) * sinf(tip),
            sinf(turn) * cosf(tip),
            cosf(turn) * cosf(tip),
        ]
    }

    /// The angle in radians counter-clockwise from +X that row `row` of a turning sprite faces.
    pub fn facing(&self, row: u32) -> f32 {
        2.0 * PI * row as f32 / self.directions as f32
    }
}

fn radians(degrees: f32) -> f32 {
    degrees * (PI / 180.0)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Whether `name` is a single plain file stem that can't escape `looks/`.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built_in(name: &str) -> Look {
        let found = Look::BUILT_IN
            .iter()
            .find(|(built_in, _)| *built_in == name);
        found.expect("built in").1.clone()
    }

    fn near(a: &[f32], b: &[f32]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    /// Every built-in look passes its own check.
    #[test]
    fn built_in_looks_check() {
        for (name, look) in Look::BUILT_IN {
            look.check()
                .unwrap_or_else(|failure| panic!("{name}: {failure}"));
        }
    }

    /// `iso`'s camera is the engine's bake's by default (gg-engine's `Bake::camera`), and its
    /// ground metres are 2:1 diamonds.
    #[test]
    fn iso_is_the_bakes_camera() {
        let iso = built_in("iso");
        let bake = [0.461_939_75, 0.191_341_73, 0.331_413_6, 0.800_103_1];
        assert!(near(&iso.rotation(), &bake), "{:?}", iso.rotation());
        let east = iso.screen([1.0, 0.0, 0.0]);
        assert!((east[0] / east[1] - 2.0).abs() < 1e-4, "{east:?}");
    }

    /// In `oblique`, screen x is x and screen y is −(y + z), at 64 pixels a metre.
    #[test]
    fn oblique_draws_height_at_full_size() {
        let oblique = built_in("oblique");
        for point in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.3, -2.0, 0.7],
        ] {
            let expected = [point[0] * 64.0, -(point[1] + point[2]) * 64.0];
            let seen = oblique.screen(point);
            assert!(near(&seen, &expected), "{point:?}: {seen:?}");
        }
    }

    /// The camera's axes are a right-handed orthonormal frame.
    #[test]
    fn axes_are_orthonormal() {
        let look = Look {
            pitch: 37.0,
            yaw: -71.0,
            ..built_in("iso")
        };
        let (r, u, b) = (look.right(), look.up(), look.back());
        for (a, c) in [(r, u), (u, b), (b, r)] {
            assert!(dot(a, c).abs() < 1e-6);
        }
        for axis in [r, u, b] {
            assert!((dot(axis, axis) - 1.0).abs() < 1e-6);
        }
        let cross = [
            r[1] * u[2] - r[2] * u[1],
            r[2] * u[0] - r[0] * u[2],
            r[0] * u[1] - r[1] * u[0],
        ];
        assert!(near(&cross, &b), "right × up is back");
    }

    /// A project's file wins over a built-in look of its name, and an unknown name fails.
    #[test]
    fn a_projects_look_is_found_first() {
        let dir = std::env::temp_dir().join(format!("gg-look-{}", std::process::id()));
        fs::create_dir_all(dir.join(Look::FOLDER)).expect("made");
        let text = "(pitch: 90.0, yaw: 0.0, square: false, pixels_per_metre: 32.0, directions: 1, \
                    light: (0.0, 0.0, 1.0))";
        fs::write(dir.join("looks/oblique.ron"), text).expect("written");
        let found = Look::find(&dir, "oblique").expect("found");
        assert_eq!(found.pitch, 90.0);
        assert_eq!(Look::find(&dir, "iso").expect("built in"), built_in("iso"));
        let missing = Look::find(&dir, "nope").expect_err("missing");
        assert_eq!(missing.code, codes::LOOK_MISSING.as_str());
        fs::write(dir.join("looks/flat.ron"), text.replace("90.0", "0.0")).expect("written");
        assert_eq!(
            Look::find(&dir, "flat").expect_err("bad").code,
            codes::LOOK_BAD.as_str()
        );
        fs::remove_dir_all(&dir).expect("removed");
    }

    /// Look names that aren't plain file stems are rejected before touching the filesystem.
    #[test]
    fn invalid_look_names_are_rejected() {
        let dir = std::env::temp_dir().join(format!("gg-look-invalid-{}", std::process::id()));
        fs::create_dir_all(dir.join(Look::FOLDER)).expect("made");
        let text = "(pitch: 90.0, yaw: 0.0, square: false, pixels_per_metre: 32.0, directions: 1, \
                    light: (0.0, 0.0, 1.0))";
        // Put a valid look outside `looks/` so traversal would have loaded it.
        fs::write(dir.join("evil.ron"), text).expect("written");
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "/etc/passwd",
            "a/b",
            r"a\b",
            "C:foo",
            "a\0b",
            "a\nb",
            "a\rb",
            "a\x1bb",
            "a\x7fb",
        ] {
            let error = Look::find(&dir, bad).expect_err(bad);
            assert_eq!(error.code, codes::LOOK_BAD.as_str(), "{bad:?}: {error}");
        }
        fs::remove_dir_all(&dir).expect("removed");
    }
}
