//! Tells the game's code `GG_SOURCE`, the digest of what it's compiled from.
//!
//! The game's sessions name its build by that digest. The script also gives the game's Windows
//! executable version info, as gg-api's `build` says.

fn main() -> Result<(), gg_api::Failure> {
    gg_api::build::emit()
}
