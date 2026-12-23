//! A recipe is published when its stamp names both the requested inputs and the files on disk.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};

use gg_api::Failure;
use gg_art::recipe::{self, Place, Recipe, Stamp};
use serde_json::{Value, json};

use super::Verdict;
pub(super) use crate::art::digest;
use crate::{art, game, runs};

type Files = BTreeMap<String, String>;

pub(super) fn check(pick: &game::Pick, name: &str, deadline: Instant) -> Result<Verdict, Failure> {
    let place = art::place_of(pick.project.as_deref())?;
    // A completed publication needs neither a running game nor cargo.
    let targets = OnceCell::new();
    let failed = |key: &str| {
        let dirs =
            targets.get_or_init(|| game::targets(pick.project.as_deref()).unwrap_or_default());
        runs::recipe_failure(dirs, pick, name, key)
    };
    let result = wait(&place, name, deadline, failed);
    Ok(result.unwrap_or_else(|error| {
        Verdict::Failed(json!({"stage":"published", "recipe":name, "error":error}))
    }))
}

/// The inputs include the recipe's own text. Only changes to this recipe matter during a bake.
fn wait(
    place: &Place,
    name: &str,
    deadline: Instant,
    failed: impl Fn(&str) -> Option<Value>,
) -> Result<Verdict, Failure> {
    let (recipe, inputs) = place.build_inputs(name)?;
    let key = digest(&inputs);
    let mut recheck = Instant::now() + Duration::from_secs(1);
    loop {
        let stamp = Stamp::read(place, name)?;
        let result = if let Some(stamp) = &stamp
            && stamp.is_of(&inputs)
            && stamp.changed(place, name, &recipe).is_empty()
        {
            Some(outputs(place, name, &recipe, stamp)?)
        } else {
            failed(&key).map(|error| {
                Verdict::Failed(json!({"stage":"build","recipe":name,
                "digest":key,"error":error}))
            })
        };
        // Rehash large inputs only occasionally while waiting, and before accepting an outcome.
        if result.is_some() || Instant::now() >= recheck.min(deadline) {
            let mut current = Files::new();
            for input in inputs.keys() {
                current.extend(place.now(input)?.map(|hash| (input.clone(), hash)));
            }
            if current != inputs {
                return Ok(Verdict::Superseded(
                    json!({"stage":"published","recipe":name,
                    "digest":key,"current":digest(&current),"path":difference(&inputs, &current)}),
                ));
            }
            recheck = Instant::now() + Duration::from_secs(1);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Verdict::Incomplete(
                json!({"stage":"published","recipe":name,
                "digest":key,"reason":"deadline", "stamped":stamp.as_ref().map(|s| digest(&s.inputs)),
                "path":stamp.as_ref().and_then(|s| difference(&s.inputs, &inputs))}),
            ));
        }
        if let Some(result) = result
            && Stamp::read(place, name)? == stamp
        {
            return Ok(result);
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn difference<'a>(a: &'a Files, b: &'a Files) -> Option<&'a String> {
    a.keys()
        .chain(b.keys())
        .filter(|path| a.get(*path) != b.get(*path))
        .min()
}

fn outputs(place: &Place, name: &str, recipe: &Recipe, stamp: &Stamp) -> Result<Verdict, Failure> {
    let mut result = json!({"recipe":name, "stage":"published","digest":digest(&stamp.inputs)});
    if !stamp.found.is_empty() {
        result["found"] = json!(stamp.found.counts);
        result["findings"] = json!(stamp.found.findings);
    }
    let sheet = recipe.bake.iter().flat_map(|bake| {
        let base = place.asset(&bake.sheet);
        [gg_api::Sheet::EXTENSION, "png", "normal.png", "surface.png"]
            .map(|ext| base.with_added_extension(ext))
    });
    let writes = recipe.writes();
    for path in writes.iter().map(|path| place.asset(path)).chain(sheet) {
        let path = place.shown(&path);
        if !stamp.outputs.contains_key(&path) {
            result["path"] = json!(path);
            result["reason"] = json!("unstamped");
            return Ok(Verdict::Failed(result));
        }
    }
    // Stamp::read rejects empty output sets and unsafe paths. Links must stay in the project too.
    let root = fs::canonicalize(&place.project).map_err(|e| {
        Failure::new(
            crate::codes::GG_IO,
            format!("{}: {e}", place.project.display()),
        )
    })?;
    for (path, expected) in &stamp.outputs {
        let file = place.project.join(path);
        let actual = match fs::canonicalize(&file) {
            Ok(file) if file.starts_with(&root) && file.is_file() => {
                recipe::hash_if_present(&file)?
            }
            Ok(_) => {
                result["path"] = json!(path);
                result["reason"] = json!("not_project_file");
                return Ok(Verdict::Failed(result));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(Failure::new(
                    crate::codes::GG_IO,
                    format!("{}: {e}", file.display()),
                ));
            }
        };
        if actual.as_ref() != Some(expected) {
            result["path"] = json!(path);
            result["reason"] = json!(if actual.is_some() {
                "edited"
            } else {
                "missing"
            });
            result["expected"] = json!(expected);
            result["actual"] = json!(actual);
            return Ok(Verdict::Failed(result));
        }
    }
    result["outputs"] = json!(stamp.outputs.len());
    result["outputs_digest"] = json!(digest(&stamp.outputs));
    Ok(Verdict::Ready(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_follows_the_saved_version_through_publication() {
        let dir = std::env::temp_dir().join(format!("gg-publish-{}", gg_api::nonce().unwrap()));
        let place = Place {
            project: dir.clone(),
            assets: dir.join("icons"),
            engine: None,
        };
        fs::create_dir_all(place.folder()).unwrap();
        fs::create_dir_all(&place.assets).unwrap();
        let source = place.recipe("disc").unwrap();
        let recipe = r#"(craft: Some((app: "vectorcraft", steps: "draw.json", writes: ["a.png", "b.png"])))"#;
        fs::write(&source, recipe).unwrap();
        let script = place.folder().join("draw.json");
        fs::write(&script, "first").unwrap();
        let a = place.asset("a.png");
        let b = place.asset("b.png");
        fs::write(&a, "first picture").unwrap();
        fs::write(&b, "second picture").unwrap();
        let stamp = Stamp {
            inputs: place.build_inputs("disc").unwrap().1,
            outputs: Stamp::hashes(&place, &["icons/a.png".into(), "icons/b.png".into()]).unwrap(),
            found: recipe::Found::of(&[json!({"code":"px.unlined"})]),
        };
        let later = Instant::now() + Duration::from_secs(30);
        assert!(matches!(
            wait(&place, "disc", Instant::now(), |_| None),
            Ok(Verdict::Incomplete(_))
        ));
        // Publish between polls after the waiter has bound the inputs.
        let result = wait(&place, "disc", later, |key| {
            assert_eq!(key, digest(&stamp.inputs));
            stamp.write(&place, "disc").unwrap();
            None
        })
        .unwrap();
        assert!(matches!(result, Verdict::Ready(value)
            if value["outputs_digest"] == digest(&stamp.outputs) && value["found"]["px.unlined"] == 1));
        fs::write(&b, "repainted").unwrap();
        let result = wait(&place, "disc", later, |_| None).unwrap();
        assert!(matches!(result, Verdict::Failed(value)
            if value["path"] == "icons/b.png" && value["actual"] == gg_sha256::sha256(b"repainted")));
        // The stamp covers both files but a newer script now needs a build.
        fs::write(&script, "second").unwrap();
        let failure = json!({"code":"art.unwritten"});
        let result = wait(&place, "disc", later, |_| Some(failure.clone())).unwrap();
        assert!(matches!(result, Verdict::Failed(value) if value["error"] == failure));
        let result = wait(&place, "disc", later, |_| {
            fs::write(&source, format!("{recipe}\n")).unwrap();
            Some(failure.clone())
        })
        .unwrap();
        assert!(matches!(result, Verdict::Superseded(value) if value["path"] == "art/disc.art"));
        fs::remove_dir_all(dir).unwrap();
    }
}
