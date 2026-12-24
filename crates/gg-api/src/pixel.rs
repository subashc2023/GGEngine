//! A pixel's reading: what shading takes and makes at one pixel of a game's view.
//!
//! `gg pixel` and the editor's Pixel tool use it. A reading takes captures of the pixel, one per
//! part of shading. The first frame reads the entity too. Every frame reports the view it drew.

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::codes;
use crate::{Captured, Failure, Picked, Projection, Viewpoint, ViewportState, while_paused};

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

/// What a pixel's capture adds to its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    /// The view and frame.
    View,
    /// Also read the entity from that frame's IDs.
    Pick,
}

/// What identifies the view across a pixel's captures.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// The run, as `viewport` gives it.
    pub run: u64,
    /// Whether this frame shows the game's own view.
    pub own: bool,
    /// The effective viewpoint, including the projection fitted to the view.
    pub viewpoint: Viewpoint,
    pub viewport_revision: u64,
    /// Changes between samples when the world, its reflected state or its asset catalog changes.
    pub world_revision: u64,
}

/// What `capture` with a [probe](crate::Capture::probe) answers.
#[derive(Debug, Serialize, Deserialize)]
pub struct Sample {
    #[serde(flatten)]
    pub captured: Captured,
    pub view: View,
    pub frame: u64,
    /// Only with [`Probe::Pick`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity: Option<Picked>,
}

/// Where a reading came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Source {
    #[serde(flatten)]
    pub view: View,
    /// The frames of the view as shown, each of [`SHADING`], and the depth, in that order.
    pub frames: [u64; CAPTURES],
}

/// What shading took and made at a pixel of the view, as [`read`] answers.
///
/// Each value is `None` where the pixel is outside the view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pixel {
    /// The frames and view checked by [`read`]. Absent for [`decode`]'s unverified inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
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
/// Pauses a playing game meanwhile ([`while_paused`]). Each of the view as shown, [`SHADING`]
/// and the depth takes a capture. The first capture reads the entity from the same frame.
///
/// Fails as the calls fail, with `api.protocol` for a malformed answer, or with `api.view_changed`
/// if the captures disagree about the world or view.
pub fn read(
    call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    at: [f64; 2],
    own: bool,
) -> Result<Pixel, Failure> {
    while_paused(call, |call| {
        let mut capture = |mode: Option<Value>| {
            let probe = if mode.is_some() {
                Probe::View
            } else {
                Probe::Pick
            };
            let mut params = json!({"at": at, "own": own, "probe": probe});
            if let Some(mode) = mode {
                params["view_mode"] = mode;
            }
            let answer = call("capture", params)?;
            serde_json::from_str::<Sample>(answer.get()).map_err(|error| {
                Failure::new(codes::API_PROTOCOL, format!("`capture` answered {error}"))
            })
        };
        let first = capture(None)?;
        let entity = first
            .entity
            .ok_or_else(|| Failure::new(codes::API_PROTOCOL, "`capture` left out the pick"))?;
        let view = first.view;
        if view.own != own {
            return Err(Failure::new(
                codes::API_PROTOCOL,
                "`capture` answered another view",
            ));
        }
        let mut frames = [first.frame; CAPTURES];
        let mut captured = Vec::with_capacity(CAPTURES);
        captured.push(first.captured);
        let modes = SHADING
            .iter()
            .map(|name| json!(name))
            .chain([json!({"image": DEPTH})]);
        for mode in modes {
            let next = capture(Some(mode))?;
            let a = &captured[0];
            let b = &next.captured;
            if view != next.view
                || (a.width, a.height, a.ticks, a.streaming)
                    != (b.width, b.height, b.ticks, b.streaming)
            {
                let message = format!(
                    "the world or view changed between frames {} and {} of the pixel reading. Retry with a steady view",
                    first.frame, next.frame
                );
                return Err(Failure::new(codes::API_VIEW_CHANGED, message));
            }
            frames[captured.len()] = next.frame;
            captured.push(next.captured);
        }
        let captured = captured
            .try_into()
            .expect("the view, each part of shading and the depth");
        let mut pixel = decoded(&captured, at, &entity, Some(view.viewpoint.projection));
        pixel.source = Some(Source { view, frames });
        Ok(pixel)
    })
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
    decoded(
        captured,
        at,
        picked,
        viewport.seen.map(|seen| seen.projection),
    )
}

fn decoded(
    captured: &[Captured; CAPTURES],
    at: [f64; 2],
    picked: &Picked,
    projection: Option<Projection>,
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
    let near = match projection {
        Some(Projection::Perspective { near, .. }) => Some(f64::from(near)),
        _ => None,
    };
    Pixel {
        source: None,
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
fn captured_depth(depth: &Captured) -> Option<f64> {
    depth.pixel.map(|[byte, ..]| match byte {
        0 => 0.0,
        byte => libm::pow(2.0, 24.0 * (unit(byte) - 1.0)),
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
pub fn linear(byte: u8) -> f64 {
    let encoded = unit(byte);
    if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        libm::pow((encoded + 0.055) / 1.055, 2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paused game still accepts edits, steps and camera changes. Stop at the first mismatch
    /// and restore play even on failure.
    #[test]
    fn a_pixel_rejects_mixed_frames_and_resumes_the_game() {
        for field in [
            "/view/run",
            "/view/world_revision",
            "/view/viewport_revision",
            "/view/viewpoint/position/0",
            "/view/viewpoint/projection/Perspective/near",
            "/ticks",
            "/width",
            "/height",
        ] {
            let mut calls = Vec::new();
            let call = |method: &str, params: Value| {
                calls.push(method.to_owned());
                let answer = match method {
                    "status" => json!({
                        "ticks": 1, "paused": false, "stopped": false, "frames": 1,
                        "entities": 0, "view": null, "scene": null, "unsaved": false
                    }),
                    "pause" | "resume" => Value::Null,
                    "capture" => {
                        let mut sample = json!({
                            "ticks": 1, "width": 4, "height": 2, "frame": calls.len(),
                            "view": {
                                "run": 1, "own": false, "world_revision": 1, "viewport_revision": 1,
                                "viewpoint": {
                                    "position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                                    "projection": {"Perspective": {"fov": 1, "near": 0.1}}
                                }
                            },
                            "entity": {"id": null, "name": null}
                        });
                        if params["probe"] == "view" {
                            *sample.pointer_mut(field).expect("a sample field") = json!(9);
                        }
                        sample
                    }
                    _ => panic!("unexpected call to {method}"),
                };
                Ok(RawValue::from_string(answer.to_string()).expect("JSON"))
            };
            let failure = read(call, [1.0, 0.5], false).expect_err(field);
            assert_eq!(failure.code, "api.view_changed", "{field}");
            assert_eq!(calls, ["status", "pause", "capture", "capture", "resume"]);
        }
    }

    /// A capture of a 4 by 2 view.
    fn captured(pixel: Option<[u8; 4]>) -> Captured {
        Captured {
            path: None,
            width: 4,
            height: 2,
            pixel,
            ticks: 9,
            streaming: false,
            paths: None,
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
