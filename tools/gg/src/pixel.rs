//! `gg pixel`: what shading takes and makes at one pixel of a game's view, as JSON.

use gg_api::Failure;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::codes;
use crate::game::{self, Pick};

/// Returns `at`, a pixel `[x, y]` from the view's top left.
///
/// Fails with `gg.args` for a number that's negative or not finite.
pub(crate) fn checked(at: [f64; 2]) -> Result<[f64; 2], Failure> {
    if at.iter().all(|axis| axis.is_finite() && *axis >= 0.0) {
        return Ok(at);
    }
    let message = format!("a pixel's X and Y are numbers, not negative, not {at:?}");
    Err(Failure::new(codes::GG_ARGS, message))
}

/// Reads pixel `at` of the game's view, or its own with `own`.
///
/// Fails like the calls do, and with `api.protocol` for an answer the API doesn't define.
pub(crate) fn run(pick: &Pick, at: [f64; 2], own: bool) -> Result<Value, Failure> {
    let mut client = game::connect(pick)?;
    let call = |method: &str, params: Value| {
        (client.call(method, params)).map_err(|failure| game::waits(pick, method, failure))
    };
    read(call, at, own)
}

/// Does what [`run`] does, through `call`.
fn read(
    call: impl FnMut(&str, Value) -> Result<Box<RawValue>, Failure>,
    at: [f64; 2],
    own: bool,
) -> Result<Value, Failure> {
    gg_api::pixel::read(call, at, own).map(|read| printed(&read))
}

/// Returns `read` as JSON, with fields in name order.
fn printed(read: &gg_api::pixel::Pixel) -> Value {
    serde_json::to_value(read).expect("a reading always serializes")
}

#[cfg(test)]
mod tests {
    use gg_api::pixel::SHADING;
    use serde_json::json;

    use super::*;

    /// The first capture reads the entity. Each capture uses the game's own viewpoint.
    #[test]
    fn a_reading_captures_and_picks_in_one_paused_world() {
        let mut got = Vec::new();
        let call = |method: &str, params: Value| {
            got.push(match params.get("view_mode") {
                Some(view_mode) => format!("{method} {view_mode}"),
                None => method.to_owned(),
            });
            let answer = match method {
                "status" => json!({
                    "ticks": 0, "paused": true, "stopped": false, "frames": 0,
                    "entities": 0, "view": null, "scene": null, "unsaved": false,
                }),
                "capture" => {
                    assert_eq!(params["at"], json!([3.0, 1.0]));
                    assert_eq!(params["own"], json!(true));
                    let first = params.get("view_mode").is_none();
                    assert_eq!(params["probe"], if first { "pick" } else { "view" });
                    json!({
                        "path": null, "width": 4, "height": 2, "pixel": [255, 0, 0, 255],
                        "ticks": 0, "frame": got.len(),
                        "view": {
                            "run": 1, "viewport_revision": 2, "world_revision": 3, "own": true,
                            "viewpoint": {
                                "position": [0, 0, 0], "rotation": [0, 0, 0, 1],
                                "projection": {"Perspective": {"near": 0.25, "fov": 1.0}}
                            }
                        },
                        "entity": first.then(|| json!({"id": "0000000000000001", "name": "Player"}))
                    })
                }
                _ => panic!("unexpected call to {method}"),
            };
            Ok(RawValue::from_string(answer.to_string()).expect("JSON"))
        };
        let reading = read(call, [3.0, 1.0], true).expect("a reading");
        let mut want = vec!["status".to_owned(), "capture".to_owned()];
        want.extend(SHADING.iter().map(|name| format!("capture \"{name}\"")));
        want.push(r#"capture {"image":"view depth"}"#.to_owned());
        assert_eq!(got, want);
        assert_eq!(reading["distance"], json!(0.25));
        assert_eq!(reading["entity"]["name"], "Player");
        assert_eq!(reading["source"]["frames"][0], 2);
        assert_eq!(reading["source"]["frames"][SHADING.len() + 1], got.len());
        assert_eq!(reading["metallic"], json!(1.0));
        assert_eq!(checked([3.0, 0.5]).ok(), Some([3.0, 0.5]));
        for at in [
            [-1.0, 0.0],
            [0.0, -0.5],
            [f64::NAN, 0.0],
            [0.0, f64::INFINITY],
        ] {
            let code = checked(at).err().map(|failure| failure.code);
            assert_eq!(code.as_deref(), Some(codes::GG_ARGS.as_str()), "{at:?}");
        }
    }
}
