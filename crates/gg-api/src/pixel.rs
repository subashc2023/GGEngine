//! A pixel's reading: what shading takes and makes at one pixel of a game's view.
//!
//! `gg pixel` and the editor's Pixel tool use it. A reading takes captures of the pixel, one per
//! part of shading, then a `pick` and a `viewport`, all of one world.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::codes;
use crate::{Captured, Failure, Picked, Projection, ViewportState, while_paused};

/// The parts of shading a reading captures, named like a capture's `view_mode` and [`Pixel`]'s
/// fields.
pub const SHADING: [&str; 13] = [
    "base_color",
    "normal",
    "vertex_normal",
    "metallic",
    "roughness",
    "occlusion",
    "emissive",
    "direct_light",
    "sky_light",
    "reflection",
    "specular_color",
    "diffuse_light",
    "specular_light",
];

/// The image whose pixel gives the depth.
const DEPTH: &str = "view depth";

/// How many captures a reading takes: the view as shown, each part of shading, and the depth.
pub const CAPTURES: usize = SHADING.len() + 2;

/// What the answer says about the precision of its numbers.
const QUANTIZED: &str = "every value is read from an 8-bit pixel, so it's good to about 1/255; \
                         `distance` to about 3%";

/// What shading took and made at a pixel of the view, as [`read`] answers.
///
/// Each value is `None` where the pixel is outside the view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pixel {
    /// The pixel, `[x, y]` from the view's top left.
    pub at: [f64; 2],
    /// The view's `[width, height]` in pixels.
    pub size: [u32; 2],
    /// The ticks the simulation had run in the frame the captures show.
    pub ticks: u64,
    /// Linear RGB, each channel from 0, its sRGB byte decoded. Past 1 is shown as 1.
    pub base_color: Option<[f64; 3]>,
    /// The normal with its normal map: a world-space unit vector, `[x, y, z]`.
    ///
    /// Each axis is from -1 to 1: its byte over 255, times 2, less 1. Because it's read from
    /// bytes, it isn't exactly of unit length.
    pub normal: Option<[f64; 3]>,
    /// Like `normal`, without its normal map.
    pub vertex_normal: Option<[f64; 3]>,
    /// 0 to 1: its byte over 255, read from red.
    pub metallic: Option<f64>,
    /// Like `metallic`, from 0.045, the least shading takes.
    pub roughness: Option<f64>,
    /// Like `metallic`: the share of the light from all around that reaches the point.
    pub occlusion: Option<f64>,
    /// Like `base_color`.
    pub emissive: Option<[f64; 3]>,
    /// What the point reflects head-on, like `base_color`.
    pub specular_color: Option<[f64; 3]>,
    /// The frame's lights' light as the view shows it, exposed and tonemapped.
    ///
    /// It's sRGB bytes, `[r, g, b]`, neither linear nor in physical units.
    pub direct_light: Option<[u8; 3]>,
    /// Like `direct_light`: the light from all around.
    pub sky_light: Option<[u8; 3]>,
    /// Like `direct_light`: the light from the view's reflection.
    pub reflection: Option<[u8; 3]>,
    /// Like `direct_light`: the light the point diffuses, of all three.
    pub diffuse_light: Option<[u8; 3]>,
    /// Like `direct_light`: the light the point reflects, of all three.
    pub specular_light: Option<[u8; 3]>,
    /// The view's pixel as it's drawn, with all the view adds to the light, like `direct_light`.
    pub shown: Option<[u8; 3]>,
    /// The reversed depth the view drew, 1 at the near plane and smaller farther off.
    ///
    /// It's `2^(24 * (byte / 255 - 1))`. 0 where the byte is 0: nothing drew, or the depth is past
    /// about 2^-24.
    pub depth: Option<f64>,
    /// `near / depth` in world units: how far the point is along the way the viewpoint faces.
    ///
    /// It isn't the distance from the viewpoint's position. `None` where `depth` is 0. `None` for a
    /// view without a perspective projection too, because its depth isn't reversed this way.
    pub distance: Option<f64>,
    /// The entity at the pixel, as `pick` answers it.
    pub entity: Picked,
    /// A note that the values are 8-bit.
    pub quantized: String,
}

/// Reads pixel `at` of the game's view as shown, or its own with `own`, through `call`.
///
/// It pauses a playing game meanwhile ([`while_paused`]), so everything it reads is of one world.
/// It takes a frame per capture: the view as shown, each of [`SHADING`] and the depth. Then it
/// calls `pick` and `viewport`.
///
/// Fails as the calls fail. Fails with `api.protocol` for an answer that isn't what the API says.
pub fn read(
    call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    at: [f64; 2],
    own: bool,
) -> Result<Pixel, Failure> {
    let unread = |method: &str, error: serde_json::Error| {
        Failure::new(codes::API_PROTOCOL, format!("`{method}` answered {error}"))
    };
    let mut params = json!({"at": at});
    if own {
        params["own"] = json!(true);
    }
    let modes = (SHADING.iter())
        .map(|name| json!(name))
        .chain([json!({"image": DEPTH})]);
    let modes: Vec<Value> = modes.collect();
    let (captured, picked, viewport) = while_paused(call, |call| {
        let mut captured = Vec::with_capacity(CAPTURES);
        let view = call("capture", params.clone())?;
        captured
            .push(serde_json::from_str::<Captured>(view.get()).map_err(|e| unread("capture", e))?);
        for mode in &modes {
            let mut moded = params.clone();
            moded["view_mode"] = mode.clone();
            let taken = call("capture", moded)?;
            let taken = serde_json::from_str(taken.get()).map_err(|e| unread("capture", e))?;
            captured.push(taken);
        }
        let picked = call("pick", json!({"at": at}))?;
        let picked = serde_json::from_str::<Picked>(picked.get()).map_err(|e| unread("pick", e))?;
        let viewport = call("viewport", Value::Null)?;
        let viewport = serde_json::from_str::<ViewportState>(viewport.get())
            .map_err(|e| unread("viewport", e))?;
        Ok((captured, picked, viewport))
    })?;
    let captured: [Captured; CAPTURES] = captured
        .try_into()
        .expect("a capture of the view, of each part of shading and of the depth");
    Ok(decode(&captured, at, &picked, &viewport))
}

/// The reading of pixel `at`, from its captures' answers, its `pick` and its `viewport`.
///
/// `captured` holds the view as shown, each of [`SHADING`], then the depth.
pub fn decode(
    captured: &[Captured; CAPTURES],
    at: [f64; 2],
    picked: &Picked,
    viewport: &ViewportState,
) -> Pixel {
    let [view, shading @ .., depth] = captured;
    let [
        base_color,
        normal,
        vertex_normal,
        metallic,
        roughness,
        occlusion,
        emissive,
        direct_light,
        sky_light,
        reflection,
        specular_color,
        diffuse_light,
        specular_light,
    ] = shading;
    let bytes = |captured: &Captured| captured.pixel.map(|[r, g, b, _]| [r, g, b]);
    let read = |captured: &Captured, read: fn(u8) -> f64| bytes(captured).map(|rgb| rgb.map(read));
    let value = |captured: &Captured| captured.pixel.map(|[red, ..]| unit(red));
    let reversed = captured_depth(depth);
    let near = match viewport.seen.map(|seen| seen.projection) {
        Some(Projection::Perspective { near, .. }) => Some(f64::from(near)),
        _ => None,
    };
    Pixel {
        at,
        size: [view.width, view.height],
        ticks: view.ticks,
        base_color: read(base_color, linear),
        normal: read(normal, signed),
        vertex_normal: read(vertex_normal, signed),
        metallic: value(metallic),
        roughness: value(roughness),
        occlusion: value(occlusion),
        emissive: read(emissive, linear),
        specular_color: read(specular_color, linear),
        direct_light: bytes(direct_light),
        sky_light: bytes(sky_light),
        reflection: bytes(reflection),
        diffuse_light: bytes(diffuse_light),
        specular_light: bytes(specular_light),
        shown: bytes(view),
        depth: reversed,
        distance: (reversed.filter(|depth| *depth > 0.0).zip(near)).map(|(d, n)| n / d),
        entity: picked.clone(),
        quantized: QUANTIZED.to_owned(),
    }
}

/// The reversed depth at a capture of the depth's pixel. 0 for byte 0, where nothing drew.
// The workspace bans std's powers for the simulation's bits. These read 8-bit bytes, good to 1/255
// on any platform.
#[allow(clippy::disallowed_methods)]
fn captured_depth(depth: &Captured) -> Option<f64> {
    depth.pixel.map(|[byte, ..]| match byte {
        0 => 0.0,
        byte => 2f64.powf(24.0 * (unit(byte) - 1.0)),
    })
}

/// `byte` over 255.
fn unit(byte: u8) -> f64 {
    f64::from(byte) / 255.0
}

/// `byte` over 255, times 2, less 1: from -1 to 1.
fn signed(byte: u8) -> f64 {
    unit(byte) * 2.0 - 1.0
}

/// The linear value of `byte`, an sRGB-encoded channel.
// Like in `captured_depth`, the platform's precision of `powf` is beyond what a byte holds.
#[allow(clippy::disallowed_methods)]
pub fn linear(byte: u8) -> f64 {
    let encoded = unit(byte);
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A capture of a 4 by 2 view.
    fn captured(pixel: Option<[u8; 4]>) -> Captured {
        Captured {
            path: None,
            width: 4,
            height: 2,
            pixel,
            ticks: 9,
            streaming: false,
        }
    }

    fn viewport(projection: Option<Projection>) -> ViewportState {
        let seen = projection.map(|projection| crate::Viewpoint {
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            projection,
        });
        let state = json!({
            "viewpoint": null, "outline": null, "grid": null, "colliders": null,
            "by": {}, "revision": 1, "run": 1, "seen": seen,
        });
        serde_json::from_value(state).expect("a viewport")
    }

    /// The reading of captures of `bytes`, in `decode`'s order, as JSON.
    fn reading_of(bytes: [Option<[u8; 4]>; CAPTURES], viewport: &ViewportState) -> Value {
        let captured = bytes.map(captured);
        let picked = Picked {
            id: Some("2b7e151628aed2a6".to_owned()),
            name: None,
            parent: None,
            parent_name: None,
        };
        let reading = decode(&captured, [1.0, 0.5], &picked, viewport);
        serde_json::to_value(reading).expect("a reading always serializes")
    }

    fn close(value: &Value, want: f64, tolerance: f64) {
        let value = value.as_f64().expect("a number");
        assert!((value - want).abs() <= tolerance, "{value} isn't {want}");
    }

    /// Each field reads its bytes like the `ViewMode` docs say.
    ///
    /// - sRGB colors read as linear.
    /// - Normals read in -1 to 1.
    /// - Scalars read from red.
    /// - Lights read as sRGB bytes.
    /// - Depth reads reversed.
    /// - Distance is from the near plane.
    #[test]
    fn a_reading_reads_each_part_as_its_bytes_say() {
        let mut bytes = [Some([0, 0, 0, 255]); CAPTURES];
        // The view, shading's parts, the depth.
        bytes[0] = Some([10, 20, 30, 255]);
        bytes[1] = Some([188, 255, 0, 255]);
        bytes[2] = Some([128, 255, 0, 255]);
        bytes[3] = Some([0, 128, 255, 255]);
        bytes[4] = Some([255, 0, 0, 255]);
        bytes[5] = Some([51, 51, 51, 255]);
        bytes[6] = Some([102, 0, 0, 255]);
        bytes[7] = Some([102, 0, 0, 255]);
        bytes[8] = Some([0, 0, 0, 255]);
        bytes[9] = Some([1, 2, 3, 255]);
        bytes[10] = Some([4, 5, 6, 255]);
        bytes[11] = Some([56, 0, 255, 255]);
        bytes[12] = Some([7, 8, 9, 255]);
        bytes[13] = Some([10, 11, 12, 255]);
        // Halfway from the near plane's white to black is 2^-12 of the near plane's depth.
        let half: f64 = 255.0 * (1.0 - 12.0 / 24.0);
        bytes[CAPTURES - 1] = Some([half.round() as u8, 0, 0, 255]);
        let perspective = Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        };
        let reading = reading_of(bytes, &viewport(Some(perspective)));
        assert_eq!(reading["at"], json!([1.0, 0.5]));
        assert_eq!(reading["size"], json!([4, 2]));
        assert_eq!(reading["ticks"], 9);
        assert_eq!(reading["shown"], json!([10, 20, 30]));
        close(&reading["base_color"][0], 0.5, 0.01);
        close(&reading["base_color"][1], 1.0, 1e-9);
        close(&reading["base_color"][2], 0.0, 1e-9);
        close(&reading["normal"][0], 0.0, 0.005);
        close(&reading["normal"][1], 1.0, 1e-9);
        close(&reading["normal"][2], -1.0, 1e-9);
        close(&reading["vertex_normal"][0], -1.0, 1e-9);
        close(&reading["vertex_normal"][1], 0.0, 0.005);
        close(&reading["vertex_normal"][2], 1.0, 1e-9);
        // Only red.
        close(&reading["metallic"], 1.0, 1e-9);
        close(&reading["roughness"], 0.2, 1e-9);
        close(&reading["occlusion"], 0.4, 1e-9);
        close(&reading["emissive"][0], linear(102), 1e-9);
        assert_eq!(reading["direct_light"], json!([0, 0, 0]));
        assert_eq!(reading["sky_light"], json!([1, 2, 3]));
        assert_eq!(reading["reflection"], json!([4, 5, 6]));
        // A dielectric's 0.04 is sRGB byte 56, in red.
        close(&reading["specular_color"][0], 0.04, 0.001);
        close(&reading["specular_color"][2], 1.0, 1e-9);
        assert_eq!(reading["diffuse_light"], json!([7, 8, 9]));
        assert_eq!(reading["specular_light"], json!([10, 11, 12]));
        // Byte 128 of 255 is 2^-12 of the depth, a little off from the 12 because it rounds.
        let depth = reading["depth"].as_f64().expect("a depth");
        assert!((1.0 / 4096.0..1.0 / 3800.0).contains(&depth), "{depth}");
        close(&reading["distance"], 0.1 / depth, 1e-4);
        assert_eq!(
            reading["entity"],
            json!({"id": "2b7e151628aed2a6", "name": null, "parent": null, "parent_name": null})
        );
        assert!(
            reading["quantized"]
                .as_str()
                .is_some_and(|note| note.contains("8-bit"))
        );
    }

    /// Only a depth drawn in a perspective view has a distance.
    ///
    /// - Depth 255 is the near plane, at the near plane's distance.
    /// - Depth 0 means nothing drew, and has no distance.
    /// - In an orthographic view, or with no view seen, a depth has no distance.
    #[test]
    fn a_depth_has_a_distance_where_something_drew_in_a_perspective() {
        let perspective = Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        };
        let orthographic = Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        };
        for (byte, projection, depth, distance) in [
            (255, Some(perspective), Some(1.0), Some(0.1)),
            (0, Some(perspective), Some(0.0), None),
            (255, Some(orthographic), Some(1.0), None),
            (255, None, Some(1.0), None),
        ] {
            let mut bytes = [Some([0, 0, 0, 255]); CAPTURES];
            bytes[CAPTURES - 1] = Some([byte, byte, byte, 255]);
            let reading = reading_of(bytes, &viewport(projection));
            assert_eq!(reading["depth"].as_f64(), depth, "{byte} {projection:?}");
            match distance {
                Some(distance) => close(&reading["distance"], distance, 1e-6),
                None => assert!(reading["distance"].is_null(), "{byte} {projection:?}"),
            }
        }
    }

    /// A pixel outside the view is `null` in every value; the size and entity still answer.
    #[test]
    fn a_pixel_outside_the_view_has_no_values() {
        let reading = reading_of([None; CAPTURES], &viewport(None));
        let nulls = SHADING.iter().chain(&["shown", "depth", "distance"]);
        for name in nulls {
            assert!(reading[*name].is_null(), "{name}");
        }
        assert_eq!(reading["size"], json!([4, 2]));
    }
}
