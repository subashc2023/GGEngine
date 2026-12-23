//! The showcase's pixel art keeps its outlines whole. `gg art draw` tells of one that's cut off or
//! uneven among findings an artist may leave. These an artist may not.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use gg_art::draw::Drawing;
use gg_art::recipe::{FAULTS, Place, Recipe, Stamp};

/// Every drawing a recipe makes has room for its line, if it has one, and lines inside it cut their
/// corners alike.
///
/// One posed by a bake is left out: the bake isn't kept, and each takes tens of seconds. Its stamp
/// says what its build found.
#[test]
fn outlines_are_whole() {
    let place = Place::of(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("the showcase's art");
    let recipes = place.names().expect("its recipes").into_iter().map(|name| {
        let file = place.recipe(&name).expect("a recipe's path");
        Recipe::read(&file).unwrap_or_else(|failure| panic!("{}", failure.message))
    });
    let files = recipes.flat_map(|recipe| recipe.draw.into_iter().map(|draw| draw.file));
    let drawings: Vec<(String, Drawing)> = files
        .map(|file| {
            let drawing = Drawing::read(&place.folder().join(&file));
            let drawing = drawing.unwrap_or_else(|failure| panic!("{}", failure.message));
            (file, drawing)
        })
        .filter(|(_, drawing)| drawing.base.is_none())
        .collect();
    assert!(drawings.len() > 30, "only {} drawings", drawings.len());
    let wrong = |(file, drawing): &(String, Drawing)| -> Vec<String> {
        let name = Path::new(file).file_stem().unwrap_or_default();
        let drawn = drawing.draw(&name.to_string_lossy(), &place.assets, &|path| {
            place.asset(path)
        });
        let findings = drawn.unwrap_or_else(|failure| panic!("{}", failure.message));
        (findings.findings.into_iter())
            .filter(|it| FAULTS.contains(&it.code))
            .map(|it| format!("{file}, {}: {}", it.about, it.message))
            .collect()
    };
    let next = AtomicUsize::new(0);
    let some = || {
        let taken = std::iter::from_fn(|| drawings.get(next.fetch_add(1, Ordering::Relaxed)));
        taken.flat_map(wrong).collect::<Vec<_>>()
    };
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8).map(|_| scope.spawn(some)).collect();
        let told = threads.into_iter().map(|thread| thread.join());
        told.flat_map(|told| told.expect("a thread that ends"))
            .collect()
    });
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// No recipe was left with an outline broken, as `gg art status --check` reads it from the stamps.
#[test]
fn stamps_hold_no_broken_outline() {
    let place = Place::of(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("the showcase's art");
    for name in place.names().expect("its recipes") {
        let stamp =
            Stamp::read(&place, &name).unwrap_or_else(|failure| panic!("{}", failure.message));
        let found = stamp
            .unwrap_or_else(|| panic!("{name} was never built"))
            .found;
        let faults: Vec<_> = found.faults().collect();
        assert!(faults.is_empty(), "{name}: {faults:?}");
    }
}
