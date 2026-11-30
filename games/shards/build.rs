//! Gives the game's code `GG_SOURCE`, the digest its sessions name its build by, and its Windows
//! executable version info. See gg-api's `build`.

fn main() -> Result<(), gg_api::Failure> {
    gg_api::build::emit()
}
