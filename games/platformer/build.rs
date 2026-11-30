//! Gives the game's code `GG_SOURCE`, the digest of what it's compiled from, and its Windows
//! executable version info. The game's sessions name its build by `GG_SOURCE`. See gg-api's
//! `build`.

fn main() -> Result<(), gg_api::Failure> {
    gg_api::build::emit()
}
