//! A recipe is published when its stamp names both the requested inputs and the files on disk.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::fs;
use std::time::{Duration, Instant};

use gg_api::{Failure, Sheet};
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

/// Checks the whole publication once more when the game accepts a texture. A sibling output
/// may have changed or disappeared while the loader caught up.
pub(super) fn current(place: &Place, name: &str, stamp: &Stamp) -> Result<bool, Failure> {
    let recipe = Recipe::read(&place.recipe(name)?)?;
    Ok(stamp.changed(place, name, &recipe).is_empty()
        && matches!(outputs(place, name, &recipe, stamp)?, Verdict::Ready(_))
        && Stamp::read(place, name)?.as_ref() == Some(stamp))
}

fn outputs(place: &Place, name: &str, recipe: &Recipe, stamp: &Stamp) -> Result<Verdict, Failure> {
    let mut result = json!({"recipe":name, "stage":"published","digest":digest(&stamp.inputs)});
    if !stamp.found.is_empty() {
        result["found"] = json!(stamp.found.counts);
        result["findings"] = json!(stamp.found.findings);
    }
    for path in recipe.required_outputs() {
        let path = place.shown(&place.assets.join(path));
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
    // Only the baked sheet knows which extra maps its models and lighting called for.
    if let Some(bake) = &recipe.bake {
        let base = place.asset(&bake.sheet);
        let sheet = Sheet::read(&base.with_added_extension(Sheet::EXTENSION))?;
        for map in &sheet.maps {
            let path = place.shown(&Sheet::picture(&base, map));
            if !stamp.outputs.contains_key(&path) {
                result["path"] = json!(path);
                result["reason"] = json!("unstamped");
                return Ok(Verdict::Failed(result));
            }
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
    fn an_unlit_bake_needs_only_the_maps_its_sheet_names() {
        let dir = std::env::temp_dir().join(format!("gg-sheet-{}", gg_api::nonce().unwrap()));
        let place = Place {
            project: dir.clone(),
            assets: dir.clone(),
            engine: None,
        };
        fs::create_dir_all(place.folder()).unwrap();
        let source = place.recipe("disc").unwrap();
        fs::write(
            &source,
            r#"(bake: Some((models: ["disc.glb"], sheet: "a", look: "flat")))"#,
        )
        .unwrap();
        let recipe = Recipe::read(&source).unwrap();
        fs::write(place.asset("a.png"), "a picture").unwrap();
        let sheet = r#"(models: ["a"], maps: ["color"], size: (4, 4), cell: (4, 4),
            gutter: 0, columns: 1, directions: 1, pixels_per_metre: 4.0, y_scale: 1.0,
            span: 1.0, pivot: (0.0, 0.0), camera: (0.0, 0.0, 0.0, 1.0), glow: 1.0)"#;
        let publish = |sheet: &str| {
            fs::write(place.asset("a.sheet"), sheet).unwrap();
            let stamp = Stamp {
                outputs: Stamp::hashes(&place, &["a.png".into(), "a.sheet".into()]).unwrap(),
                ..Stamp::default()
            };
            outputs(&place, "disc", &recipe, &stamp).unwrap()
        };
        assert!(matches!(publish(sheet), Verdict::Ready(_)));
        let lit = sheet.replace(r#""color""#, r#""color", "glow""#);
        assert!(matches!(publish(&lit), Verdict::Failed(value)
            if value["reason"] == "unstamped" && value["path"] == "a.glow.png"));
        fs::remove_dir_all(dir).unwrap();
    }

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
            ..Stamp::default()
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
        assert!(current(&place, "disc", &stamp).unwrap());
        let mut draw = Recipe::read(&source).unwrap();
        draw.draw.push(recipe::Draw {
            file: "disc.px".into(),
            sheet: "a".into(),
        });
        let missing = outputs(&place, "disc", &draw, &stamp).unwrap();
        assert!(matches!(missing, Verdict::Failed(value)
            if value["reason"] == "unstamped" && value["path"] == "icons/a.sheet"));
        fs::remove_file(&b).unwrap();
        assert!(!current(&place, "disc", &stamp).unwrap());
        fs::write(&b, "repainted").unwrap();
        assert!(!current(&place, "disc", &stamp).unwrap());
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
