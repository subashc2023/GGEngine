//! Match one published texture with the bytes the selected game's loader accepted.

use std::time::{Duration, Instant};

use gg_api::{AssetList, Failure};
use gg_art::recipe::{Place, Recipe, Stamp, hash_if_present};
use serde_json::{Value, json};

use super::{Live, Verdict, recipe};

pub(super) fn check(
    live: &mut Live<'_>,
    name: &str,
    path: &str,
    mut evidence: Value,
) -> Result<Verdict, Failure> {
    let place = crate::art::place_of(live.pick.project.as_deref())?;
    let key = place.shown(&place.asset(path));
    evidence["path"] = json!(path);
    evidence["stage"] = json!("loaded");
    let Some(stamp) = Stamp::read(&place, name)? else {
        return Ok(Verdict::Superseded(evidence));
    };
    if !same(&stamp, &evidence) {
        return Ok(Verdict::Superseded(evidence));
    }
    let Some(expected) = stamp.outputs.get(&key) else {
        evidence["reason"] = json!("not_an_output");
        return Ok(Verdict::Failed(evidence));
    };
    evidence["expected"] = json!(expected);
    if !matches!(
        path.rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg"
    ) {
        evidence["reason"] = json!("unsupported_format");
        return Ok(Verdict::Incomplete(evidence));
    }
    let mut recheck = Instant::now() + Duration::from_secs(1);
    // An asset page resolves file identities on the game's main thread.
    let mut backoff = Duration::from_millis(50);
    loop {
        let actual = texture(live, path)?;
        let accepted = actual.as_ref() == Some(expected);
        if accepted || Instant::now() >= recheck {
            if !current(&place, name, &evidence)? {
                return Ok(Verdict::Superseded(evidence));
            }
            recheck = Instant::now() + Duration::from_secs(1);
        }
        evidence["actual"] = json!(actual);
        if accepted {
            if hash_if_present(&place.asset(path))?.as_ref() != Some(expected) {
                evidence["reason"] = json!("output_changed");
                return Ok(Verdict::Superseded(evidence));
            }
            evidence["pid"] = json!(live.connection()?.welcome().pid);
            return Ok(Verdict::Ready(evidence));
        }
        if !live.pause_for(backoff) {
            if !current(&place, name, &evidence)? {
                return Ok(Verdict::Superseded(evidence));
            }
            evidence["reason"] = json!("no_matching_load");
            return Ok(Verdict::Incomplete(evidence));
        }
        backoff = (backoff * 2).min(Duration::from_millis(500));
    }
}

fn same(stamp: &Stamp, evidence: &Value) -> bool {
    evidence["digest"] == recipe::digest(&stamp.inputs)
        && evidence["outputs_digest"] == recipe::digest(&stamp.outputs)
}

fn current(place: &Place, name: &str, evidence: &Value) -> Result<bool, Failure> {
    let recipe = Recipe::read(&place.recipe(name)?)?;
    Ok(Stamp::read(place, name)?
        .is_some_and(|s| same(&s, evidence) && s.changed(place, name, &recipe).is_empty()))
}

/// Assets arrive in path order. A name on another page must never stand in for this one.
fn texture(live: &mut Live<'_>, path: &str) -> Result<Option<String>, Failure> {
    let mut skip = 0;
    loop {
        let page: AssetList = live
            .connection()?
            .call_as("assets", json!({"kind":"texture","skip":skip,"take":256}))?;
        for asset in &page.assets {
            if asset.path.as_str() == path && asset.loaded {
                return Ok(asset.loaded_sha256.clone());
            }
            if asset.path.as_str() >= path {
                return Ok(None);
            }
        }
        skip += page.assets.len();
        if page.assets.is_empty() || skip >= page.total {
            return Ok(None);
        }
    }
}
