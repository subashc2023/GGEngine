//! Code patches: finds the game's `main` and applies patches, which needs unsafe.
//!
//! `dx tools hotpatch` or `gg run` itself builds a patch against the game's `main`. The tool API's
//! `patch` delivers it.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::codes;
use gg_core::{Error, Result};
use subsecond::JumpTable;
use tracing::info;

/// Where the last restart in place's patch put each function, keyed by where the executable has it.
///
/// Both addresses are as this process loaded them. The map is empty before a restart in place. The
/// restart's layers' code calls `HotFn` with the patch's addresses, and later patches map those
/// too ([`compose`]). A restart in place drops what the one before built, so only the last one's
/// addresses matter.
///
/// A function the executable lacks isn't here, such as one of a layer type the restart added.
/// `gg run`'s own patches map those by symbol name, from where the restart's library loaded
/// ([`gg_api::Restarted::loaded`]). Patches of `dx tools hotpatch` can't, so `gg run` restarts
/// again.
static RESTARTED: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

/// Where the game's `main` is in its process: what `dx tools hotpatch` builds a patch against.
///
/// It is 0 in two cases:
///
/// - subsecond finds no exported `main` (cargo's Windows and Linux builds);
/// - debug assertions are off (subsecond's calls never look a patch up).
///
/// A cargo debug build for macOS exports `main`. Still, only patches of a `dx build --fat-binary`
/// build suit a process.
pub(crate) fn aslr_reference() -> u64 {
    // subsecond looks it up without a lock until found, so concurrent asks would race, such as
    // those of the tests that start the API.
    static REFERENCE: OnceLock<u64> = OnceLock::new();
    *REFERENCE.get_or_init(|| {
        if cfg!(debug_assertions) {
            subsecond::aslr_reference() as u64
        } else {
            0
        }
    })
}

/// Applies the patch `table` names at simulation tick `ticks`.
///
/// From then on, calls through subsecond's `HotFn` run the patch's code, such as the stack's calls
/// of layer methods. That holds for calls from the executable's code and from the code of the last
/// restart in place's patch ([`compose`]). `restarts` is set for the patch of a restart in place.
/// Later patches then map that patch's own addresses. Returns how far the library loaded from its
/// link's addresses ([`loaded`]). Logs `Code patched` with the library.
///
/// Fails with `api.patch`, changing nothing, if:
///
/// - the process refuses the table, per [`refusal`];
/// - the patch's library doesn't load;
/// - it isn't a patch of this build (one exporting no `main`; subsecond panics on it).
pub(crate) fn apply(mut table: JumpTable, ticks: u64, restarts: bool) -> Result<Option<u64>> {
    let _zone = gg_core::zone!();
    if let Some(refused) = refusal(aslr_reference(), &table) {
        return Err(refused);
    }
    let library = table.lib.clone();
    // What subsecond adds to each key, because the OS moved the executable. `refusal` keeps it
    // positive.
    let slide = aslr_reference() - table.aslr_reference;
    let keys: Vec<u64> = (table.map.keys())
        .map(|key| key.wrapping_add(slide))
        .collect();
    let mut restarted = RESTARTED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(restarted) = &*restarted {
        compose(&mut table, restarted, slide);
    }
    // One entry as the table maps it, with its key moved like subsecond moves it. It shows how far
    // subsecond moves the values.
    let probe = (table.map.iter().next()).map(|(key, value)| (key.wrapping_add(slide), *value));
    let apply = move || {
        // SAFETY: only a process that can read the session file's token can ask for a patch, and
        // only the game's user can read it. `dirs::write_private` writes the file before it holds
        // the token: mode 0600 on Unix, and a DACL allowing only its owner on Windows. The API
        // trusts that process like it trusts the user, because a made-up table could corrupt
        // memory. `gg run` asks only with a patch that `dx tools hotpatch` or gg built against this
        // process's executable and the `main` address the session file gives. gg's patches also
        // map the last restart's functions where this process said it loaded them. No value laid
        // out by code other than the patch's may reach the patch's code. A patch that lays out a
        // declared type unlike the code the process runs comes with a restart in place. That
        // restart ends the layers, drops all the run held before this applies, and builds anew
        // with the patch's code (`restart::Restart`). Any other patch carries edits only inside
        // function bodies (except items in them, and macros that may declare some). Those leave
        // each declared type laid out as before. They can still lay out anew a type a body makes,
        // and any type holding one. A closure's type follows its captures, and an `async` body's
        // the locals it keeps across an `await`. The type behind a returned `impl Trait` follows
        // the function's body. This assumes no value of such a type outlives the patch and reaches
        // the patch's code, as one a layer generic over it holds would. gg doesn't check that
        // (docs/DEFECTS.md, Tools). It applies between ticks on the main thread, the only caller of
        // `HotFn`, so no call reads the jump table as it changes.
        unsafe { subsecond::apply_patch(table) }
    };
    // subsecond panics, after loading the library and before taking its table, on a library that
    // exports no `main` and on addresses that overflow when moved. gg-core's panic hook logs it.
    match panic::catch_unwind(AssertUnwindSafe(apply)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let message = format!("can't load the patch's library {}", library.display());
            return Err(Error::new(codes::API_PATCH, message).with_source(error));
        }
        Err(_) => {
            let message = format!(
                "{} isn't a patch of this build: subsecond panicked on it",
                library.display()
            );
            return Err(Error::new(codes::API_PATCH, message));
        }
    }
    // SAFETY: the table is read on the main thread, the only one that applies patches, just after
    // this patch committed it. subsecond leaks the table, so the reference stays valid.
    let map = unsafe { subsecond::get_jump_table() }.map(|table| &table.map);
    if restarts {
        let placed = keys.iter().filter_map(|key| Some((*key, *map?.get(key)?)));
        *restarted = Some(placed.collect());
    }
    let loaded = map.and_then(|map| loaded(probe?, map));
    info!(library = %library.display(), ticks, restarts, "Code patched");
    Ok(loaded)
}

/// How far subsecond moved the values of a table when the process loaded its library.
///
/// It is the value committed `map` gives `probe`'s key, less `probe`'s value before, modulo 2^64.
/// `None` if `map` lacks the key.
fn loaded<S: BuildHasher>(probe: (u64, u64), map: &HashMap<u64, u64, S>) -> Option<u64> {
    let (key, value) = probe;
    Some(map.get(&key)?.wrapping_sub(value))
}

/// Adds the addresses the last restart in place's patch gave its functions to `table`'s map.
///
/// It adds them before subsecond moves the map by `slide`. `restarted` keys them by where the
/// executable has them. Each maps to where the patch puts the function. A key already in the map
/// stays.
///
/// The layers that patch's code built call `HotFn` with its addresses, and only this finds them. A
/// layer's methods' `call_it` keep their names as its fields change, because the symbol's hash
/// covers the generic arguments' paths, not their layouts.
fn compose(table: &mut JumpTable, restarted: &HashMap<u64, u64>, slide: u64) {
    let added: Vec<(u64, u64)> = (table.map.iter())
        .filter_map(|(key, value)| {
            let address = restarted.get(&key.wrapping_add(slide))?;
            Some((address.wrapping_sub(slide), *value))
        })
        .collect();
    for (key, value) in added {
        table.map.entry(key).or_insert(value);
    }
}

/// Why a process whose `main` is at `main` refuses patch `table` before its library loads, if it
/// does.
///
/// - `main` is 0, so the process takes no patches ([`aslr_reference`]).
/// - The table's reference is past `main`, so the patch isn't for this process. subsecond subtracts
///   the reference to find how far the OS moved the executable, and panics on a negative result.
pub(crate) fn refusal(main: u64, table: &JumpTable) -> Option<Error> {
    let message = if main == 0 {
        "this build can't take patches: subsecond finds no `main` that its executable exports, as \
         that of a debug build `dx build --fat-binary` made does"
            .to_owned()
    } else if main < table.aslr_reference {
        format!(
            "the patch isn't for this process: its table's reference, {:#x}, is past where this \
             process's `main` is, {main:#x}",
            table.aslr_reference
        )
    } else {
        return None;
    };
    Some(Error::new(codes::API_PATCH, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(lib: &str, reference: u64) -> JumpTable {
        JumpTable {
            lib: std::env::temp_dir().join(lib),
            map: Default::default(),
            aslr_reference: reference,
            new_base_address: 0,
            ifunc_count: 0,
        }
    }

    /// A process refuses a patch if its `main` is 0 or before the table's reference.
    ///
    /// It takes a patch whose reference is at or before its `main`, like dx's tables.
    #[test]
    fn a_patch_is_refused_unless_its_table_fits_the_process() {
        let main = 0x7ff6_1234_5678;
        let refused = |main, reference| {
            let refused = refusal(main, &table("patch.dll", reference));
            refused.map(|error| (error.code(), error.to_string()))
        };
        let untaken = refused(0, 0).expect("refused");
        assert!(untaken.1.contains("can't take patches"), "{}", untaken.1);
        let elsewhere = refused(main, main + 1).expect("refused");
        assert!(
            elsewhere.1.contains("isn't for this process"),
            "{}",
            elsewhere.1
        );
        assert_eq!([untaken.0, elsewhere.0], ["api.patch"; 2]);
        assert_eq!(refused(main, main), None);
        assert_eq!(refused(main, 0x1_4000_1000), None);
    }

    /// A patch that can't apply (refused, or its library doesn't load) leaves no jump table, so
    /// calls run the original code.
    #[test]
    fn a_patch_that_cant_apply_leaves_the_code_as_it_was() {
        let none = format!("gg-engine-patch-{}-none.dll", std::process::id());
        for reference in [0, u64::MAX] {
            let refused = apply(table(&none, reference), 0, false)
                .err()
                .map(|error| error.code().as_str());
            assert_eq!(refused, Some("api.patch"), "{reference:#x}");
        }
        // SAFETY: the table is read at once, and only a patch, which no test applies, changes it.
        assert!(unsafe { subsecond::get_jump_table() }.is_none());
    }

    /// A patch also maps where the last restart in place's patch put the functions.
    ///
    /// It maps them, less the slide subsecond adds back, beside where the executable has its
    /// functions. A key the patch has stays.
    #[test]
    fn a_patch_maps_where_the_last_restart_put_its_functions_too() {
        let slide = 0x1000;
        let mut patch = table("patch.dylib", 0);
        // Where the executable has two functions, before the slide, and where the patch puts them.
        patch.map.insert(0x10, 0x5010);
        patch.map.insert(0x20, 0x5020);
        // Where the last restart put the first, and a function this patch doesn't hold.
        let restarted = HashMap::from([(0x1010, 0x9_0000), (0x1030, 0x9_1000)]);
        let mut kept = table("patch.dylib", 0);
        kept.map.clone_from(&patch.map);
        compose(&mut patch, &restarted, slide);
        assert_eq!(patch.map.get(&(0x9_0000 - slide)), Some(&0x5010));
        assert_eq!(patch.map.len(), 3);
        kept.map.insert(0x9_0000 - slide, 1);
        compose(&mut kept, &restarted, slide);
        assert_eq!(kept.map.get(&(0x9_0000 - slide)), Some(&1));
    }

    /// Where a library loaded is how far its committed table's values moved, modulo 2^64.
    ///
    /// The modulo matters because a library may load below its link's addresses.
    #[test]
    fn where_the_library_loaded_is_how_far_its_values_moved() {
        let committed = HashMap::from([(0x1_0000_1010, 0x2_0000_4010)]);
        assert_eq!(
            loaded((0x1_0000_1010, 0x4010), &committed),
            Some(0x2_0000_0000)
        );
        let below = HashMap::from([(0x10, 0x5)]);
        assert_eq!(
            loaded((0x10, 0x15), &below).map(|loaded| 0x15_u64.wrapping_add(loaded)),
            Some(0x5)
        );
        assert_eq!(loaded((0x20, 0x15), &below), None);
    }
}
