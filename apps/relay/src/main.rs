//! The relay, `gg-relay`, that a session's runs meet through when they can't connect directly.
//!
//! `gg-relay --help` says how to run it. gg-relay's root says what it does.

use std::process::ExitCode;

fn main() -> ExitCode {
    gg_relay::run(std::env::args_os().skip(1))
}
