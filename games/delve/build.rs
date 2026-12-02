//! Tells the game's code `GG_SOURCE`, the digest of what it's compiled from.
//!
//! The game's sessions name its build by that digest. This also gives the game's Windows executable
//! its version info. gg-api's `build` says how.

fn main() -> Result<(), gg_api::Failure> {
    gg_api::build::emit()
}
