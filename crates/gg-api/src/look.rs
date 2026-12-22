//! Looks: a game's art style, which every sprite of it is drawn in (ARCHITECTURE.md's Art).
//!
//! A look is a project's `looks/<name>.ron`, or one of [`Look::BUILT_IN`]'s. It holds the camera,
//! the light, the ink round shapes and the palette. The baker draws sheets from it and a game's
//! camera shows them through it, so a sprite lands on the pixels its model would.
//!
//! Axes are the world's: the ground is XY, +Z up, metres. Screen pixels run right and down.

use std::{collections::BTreeMap, f32::consts::PI, fmt, fs, path::Path};

use libm::{cosf, powf, sinf};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::Failure;
use crate::codes;

/// A color, sRGB-encoded, which files write as `"#rrggbb"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hex(pub [u8; 3]);

impl Hex {
    /// Its linear red, green and blue, 0 to 1.
    pub fn linear(self) -> [f32; 3] {
        self.0.map(|byte| {
            let value = f32::from(byte) / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                powf((value + 0.055) / 1.055, 2.4)
            }
        })
    }

    /// Reads `#rrggbb`, in either case.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Self([byte(0)?, byte(2)?, byte(4)?]))
    }
}

impl fmt::Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [r, g, b] = self.0;
        write!(f, "#{r:02x}{g:02x}{b:02x}")
    }
}

impl Serialize for Hex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| D::Error::custom(format!("{text:?} isn't `#rrggbb`")))
    }
}

/// A light's color and strength. At strength 1, it alone shows a white surface facing it as white.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lamp {
    pub color: Hex,
    pub strength: f32,
}

impl Lamp {
    /// Its linear color times its strength.
    pub fn light(&self) -> [f32; 3] {
        self.color.linear().map(|channel| channel * self.strength)
    }
}

/// The light sprites are painted with: soft, shadowed and bounced, traced by the baker.
///
/// It gives a sprite form where a game lights it little or not at all. A game's own lights shade
/// the sprite on top, through its normal map.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Studio {
    /// How much of the light a sprite's colors take: 0 for the materials' flat colors, 1 for the
    /// models as lit.
    pub amount: f32,
    /// The key light, from the look's [`light`](Look::light).
    pub key: Lamp,
    /// The light from above, all around.
    pub above: Lamp,
    /// The light from below, all around. Between the two, the light is their blend.
    pub below: Lamp,
    /// A light from behind, on the side away from the key, which edges shapes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rim: Option<Lamp>,
}

/// The lines drawn round shapes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ink {
    pub color: Hex,
    /// The outline's width in pixels, outside the shape: 0 for none, at most [`Ink::MOST`].
    pub width: f32,
    /// How dark the lines inside a shape are, where its surface folds or one part passes in front
    /// of another: 0 for none to 1.
    #[serde(default)]
    pub creases: f32,
}

impl Ink {
    /// The widest an outline is, in pixels.
    pub const MOST: f32 = 16.0;
}

/// A look, as its file gives it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Look {
    /// Degrees the camera looks down from level: 0 for a platformer's side view, 90 for straight
    /// down.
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
    /// Degrees counter-clockwise from +X that row 0 of a sprite faces, seen from above. A recipe
    /// can say otherwise for its own.
    ///
    /// At yaw 0, 0 faces right and -90 faces the viewer: the model as made, whose front is −Y.
    /// Between them, such as -50, is a character running right with its face to the player.
    #[serde(default)]
    pub front: f32,
    /// Toward the key light, in the view's axes: x right, y up, z toward the viewer. Unit length.
    ///
    /// Baked shadows fall from it, and a lit sprite's preview is lit by it.
    pub light: [f32; 3],
    /// The light painted into sprites. `None` leaves their colors flat, for the game to light.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<Studio>,
    /// The lines round shapes. `None` draws none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ink: Option<Ink>,
    /// The game's colors by name, which recipes' scripts read as `args["look"]["palette"]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub palette: BTreeMap<String, Hex>,
}

/// The key light every built-in look shares: above-left, in front.
const LIGHT: [f32; 3] = [-0.481_919, 0.700_973, 0.525_73];

impl Look {
    /// The looks every project has, by name, unless its own `looks` folder has one of that name.
    pub const BUILT_IN: [(&str, Self); 3] = [
        (
            // Isometric: 2:1 diamonds, as the engine's bake has by default.
            "iso",
            Self {
                pitch: 30.0,
                yaw: 45.0,
                square: false,
                pixels_per_metre: 128.0,
                directions: 8,
                front: 0.0,
                light: LIGHT,
                studio: None,
                ink: None,
                palette: BTreeMap::new(),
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
                front: 0.0,
                light: LIGHT,
                studio: None,
                ink: None,
                palette: BTreeMap::new(),
            },
        ),
        (
            // A platformer's side view, a metre 128 pixels, sprites seen as their models are made.
            "side",
            Self {
                pitch: 0.0,
                yaw: 0.0,
                square: false,
                pixels_per_metre: 128.0,
                directions: 1,
                front: -90.0,
                light: LIGHT,
                studio: Some(Studio {
                    amount: 0.8,
                    key: Lamp {
                        color: Hex([0xff, 0xf1, 0xdc]),
                        strength: 0.75,
                    },
                    above: Lamp {
                        color: Hex([0xe6, 0xec, 0xff]),
                        strength: 0.6,
                    },
                    below: Lamp {
                        color: Hex([0x9a, 0x86, 0x9c]),
                        strength: 0.5,
                    },
                    rim: Some(Lamp {
                        color: Hex([0xff, 0xe2, 0xc4]),
                        strength: 0.6,
                    }),
                }),
                ink: None,
                palette: BTreeMap::new(),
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
            .into_iter()
            .find(|(built_in, _)| *built_in == name)
        {
            return Ok(look);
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
    /// - `look.bad`, naming the field: a pitch outside 0 to 90, below 10 when `square`; a yaw or
    ///   front that isn't finite; pixels per metre that aren't above 0 and finite; no directions; a
    ///   light that isn't of unit length, within 0.001; a studio's amount or an ink's creases
    ///   outside 0 to 1; a lamp's strength that's below 0 or past 100; an ink's width outside 0 to
    ///   [`Ink::MOST`].
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::LOOK_BAD, message));
        if !(0.0..=90.0).contains(&self.pitch) {
            return bad(format!("pitch {} isn't from 0° to 90°", self.pitch));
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
        if !self.front.is_finite() {
            return bad(format!("front {} isn't finite", self.front));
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
        if let Some(studio) = &self.studio {
            if !(0.0..=1.0).contains(&studio.amount) {
                return bad(format!(
                    "studio's amount {} isn't from 0 to 1",
                    studio.amount
                ));
            }
            let lamps = [
                ("key", Some(studio.key)),
                ("above", Some(studio.above)),
                ("below", Some(studio.below)),
                ("rim", studio.rim),
            ];
            for (name, lamp) in lamps {
                if let Some(lamp) = lamp
                    && !(0.0..=100.0).contains(&lamp.strength)
                {
                    return bad(format!(
                        "studio's {name} strength {} isn't from 0 to 100",
                        lamp.strength
                    ));
                }
            }
        }
        if let Some(ink) = &self.ink {
            if !(0.0..=Ink::MOST).contains(&ink.width) {
                return bad(format!(
                    "ink's width {} isn't from 0 to {}",
                    ink.width,
                    Ink::MOST
                ));
            }
            if !(0.0..=1.0).contains(&ink.creases) {
                return bad(format!("ink's creases {} isn't from 0 to 1", ink.creases));
            }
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
        radians(self.front) + 2.0 * PI * row as f32 / self.directions as f32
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
            .into_iter()
            .find(|(built_in, _)| *built_in == name);
        found.expect("built in").1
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

    /// In `side`, a platformer's view, screen x is x and up is z, and depth moves nothing.
    #[test]
    fn side_sees_the_world_level() {
        let side = built_in("side");
        for (point, expected) in [
            ([1.0, 0.0, 0.0], [128.0, 0.0]),
            ([0.0, 3.0, 0.0], [0.0, 0.0]),
            ([0.5, -2.0, 1.0], [64.0, -128.0]),
        ] {
            let seen = side.screen(point);
            assert!(near(&seen, &expected), "{point:?}: {seen:?}");
        }
        assert!(near(&side.back(), &[0.0, -1.0, 0.0]), "{:?}", side.back());
    }

    /// A look's file holds its whole style, and what's out of range is refused by name.
    #[test]
    fn a_look_holds_light_ink_and_palette() {
        let text = r##"(pitch: 0.0, yaw: 0.0, square: false, pixels_per_metre: 64.0, directions: 1,
            front: -50.0, light: (0.0, 0.0, 1.0),
            studio: Some((
                amount: 0.5,
                key: (color: "#ffffff", strength: 1.0),
                above: (color: "#8080ff", strength: 0.5),
                below: (color: "#402020", strength: 0.5),
            )),
            ink: Some((color: "#24142E", width: 1.5, creases: 0.5)),
            palette: {"wax": "#f6e6c6"})"##;
        let look = Look::parse(text).expect("a look");
        assert_eq!(look.palette["wax"], Hex([0xf6, 0xe6, 0xc6]));
        assert_eq!(look.studio.expect("a studio").rim, None);
        assert_eq!(look.ink.expect("ink").color.to_string(), "#24142e");
        let written = ron::to_string(&look).expect("writes");
        assert_eq!(Look::parse(&written).expect("reads back"), look);
        for (good, bad, named) in [
            ("amount: 0.5", "amount: 1.5", "amount"),
            ("strength: 1.0", "strength: -1.0", "key"),
            ("width: 1.5", "width: 99.0", "width"),
            ("creases: 0.5", "creases: 2.0", "creases"),
            ("#f6e6c6", "f6e6c6", "#rrggbb"),
        ] {
            let error = Look::parse(&text.replace(good, bad)).expect_err(bad);
            assert_eq!(error.code, codes::LOOK_BAD.as_str());
            assert!(error.message.contains(named), "{bad}: {}", error.message);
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
        fs::write(dir.join("looks/flat.ron"), text.replace("90.0", "-1.0")).expect("written");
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
