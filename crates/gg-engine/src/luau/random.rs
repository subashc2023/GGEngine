//! `math.random` (docs/LUAU.md): numbers drawn from a stream the world holds, so every peer, replay
//! and restored run draws alike.

use gg_core::{Error, Result};
use mlua::Lua;

use super::{entities, shared};
use crate::ecs::{Saved, mix64};
use crate::{Rng, World};

/// Mixed into the world's ID stream's state to seed [`Random`], so the two streams go apart.
const SALT: u64 = 0x9e37_79b9_7f4a_7c15;

/// The largest whole number `math.random` takes: 2^53. Past 2^53, numbers skip whole ones.
const WHOLE: f64 = 9_007_199_254_740_992.0;

/// The world's stream for scripts.
///
/// `math.random` draws from it in call order, every VM from the one stream. The stream is a
/// resource made as a script first draws, seeded from the world's ID stream. So runs seeded alike,
/// such as a recording and its replay, draw alike. An unseeded run draws its own. Snapshot files
/// hold the stream, so a restored run and a lockstep joiner go on from where it was. A rollback
/// takes it back with the world. The hash doesn't read it, because drawing alike is what keeps
/// peers' worlds alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Random(Rng);

impl Saved for Random {
    const NAME: &'static str = "random";

    /// The stream's state, as 16 hex digits.
    fn save(&self, _: &World) -> Result<String> {
        Ok(format!("{:016x}", self.0.state))
    }

    fn load(text: &str, _: &World) -> Result<Self> {
        let state = u64::from_str_radix(text, 16)
            .ok()
            .filter(|_| text.len() == 16);
        state.map(|state| Self(Rng::new(state))).ok_or_else(|| {
            let message = format!("`{text}` isn't a random stream's state, 16 hex digits");
            Error::new("snapshot.bad", message)
        })
    }
}

/// `world`'s stream for scripts, made if it has none.
fn stream(world: &mut World) -> &mut Rng {
    if world.resource::<Random>().is_none() {
        let seed = mix64(world.stream_state() ^ SALT);
        world.insert_resource(Random(Rng::new(seed)));
    }
    &mut world.resource_mut::<Random>().expect("inserted").0
}

/// `math.random(m?, n?)`, like Luau's but drawn from the world's stream ([`Random`]).
///
/// - Without arguments: a number from 0 up to 1, 1 left out, in steps of 2^-53.
/// - With `m`: a whole number from 1 to `m`.
/// - With `m` and `n`: a whole number from `m` to `n`.
///
/// Allocates nothing once the world has its stream.
///
/// # Errors
///
/// - `script.loading`: called as a chunk runs.
/// - `script.bad_argument`: `m` or `n` isn't a whole number within 2^53 of 0, `m` is nil beside
///   an `n`, or no whole number lies from the least to the most.
pub(super) fn random(_: &Lua, (m, n): (Option<f64>, Option<f64>)) -> mlua::Result<f64> {
    shared(|shared| {
        entities::ticking(shared, "draws random numbers")?;
        let (least, most) = match (m, n) {
            (None, None) => {
                let mut world = shared.world.borrow_mut();
                let drawn = stream(&mut world).next_u64() >> 11;
                return Ok(drawn as f64 / WHOLE);
            }
            (Some(most), None) => (1, whole(most)?),
            (Some(least), Some(most)) => (whole(least)?, whole(most)?),
            (None, Some(_)) => {
                return Err(fail(
                    "`math.random`'s first bound is nil, beside a second".to_owned(),
                ));
            }
        };
        if least > most {
            let message = format!("`math.random` draws from {least} to {most}, which hold none");
            return Err(fail(message));
        }
        // Within 2^54 + 1, so it fits.
        let span = (most - least) as u64 + 1;
        let mut world = shared.world.borrow_mut();
        let below = stream(&mut world).below(span as usize) as i64;
        Ok((least + below) as f64)
    })
}

/// `number`, a bound of `math.random`, as an integer.
///
/// Fails with `script.bad_argument` unless it's a whole number within [`WHOLE`] of 0.
fn whole(number: f64) -> mlua::Result<i64> {
    if number.fract() == 0.0 && number.abs() <= WHOLE {
        // Whole and within 2^53, so exact.
        return Ok(number as i64);
    }
    let message =
        format!("`math.random`'s bounds are whole numbers within 2^53 of 0, not {number}");
    Err(fail(message))
}

fn fail(message: String) -> mlua::Error {
    mlua::Error::external(Error::new("script.bad_argument", message))
}

#[cfg(test)]
mod tests {
    use mlua::FromLuaMulti;

    use super::super::host::lent;
    use super::super::{BUDGET, Held, Host};
    use super::*;
    use crate::grant::Grant;

    /// Runs `text` in `host`'s VM with `world` lent, as a tick does.
    fn call<R: FromLuaMulti>(host: &mut Host, world: &mut World, text: &str) -> mlua::Result<R> {
        let Host { lua, shared, .. } = host;
        lent(shared, world, || {
            shared.budget.set(BUDGET);
            lua.load(text).call(())
        })
    }

    /// Ten draws of each form.
    const DRAWS: &str = "local drawn = {}\nfor _ = 1, 10 do\n\
                         table.insert(drawn, math.random())\n\
                         table.insert(drawn, math.random(6))\n\
                         table.insert(drawn, math.random(-3, 3))\nend\nreturn drawn";

    /// Two worlds of one seed draw alike in any VM, a mod's too. A world of another seed draws
    /// its own. Each draw is within its form's range.
    #[test]
    fn worlds_of_one_seed_draw_alike() {
        let mut host = Host::new(None).expect("Luau starts");
        let held = Held::new("dice".to_owned(), Grant::default());
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        let mut world = World::seeded(7);
        let drawn: Vec<f64> = call(&mut host, &mut world, DRAWS).expect("drawn");
        let mut again = World::seeded(7);
        let redrawn: Vec<f64> = call(&mut modded, &mut again, DRAWS).expect("drawn");
        assert_eq!(drawn, redrawn);
        let mut other = World::seeded(8);
        let others: Vec<f64> = call(&mut host, &mut other, DRAWS).expect("drawn");
        assert_ne!(drawn, others);
        for three in drawn.chunks(3) {
            assert!((0.0..1.0).contains(&three[0]), "{three:?}");
            assert!((1.0..=6.0).contains(&three[1]) && three[1].fract() == 0.0);
            assert!((-3.0..=3.0).contains(&three[2]) && three[2].fract() == 0.0);
        }
        let ones: Vec<f64> = call(
            &mut host,
            &mut world,
            "return {math.random(1), math.random(5, 5)}",
        )
        .expect("1");
        assert_eq!(ones, [1.0, 5.0]);
    }

    /// The stream is the world's. A copy draws what the world would, like rollback's rerun does,
    /// and a snapshot file carries where the stream was.
    #[test]
    fn the_stream_goes_with_the_world() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::seeded(3);
        world.register_saved::<Random>().expect("registered");
        let _: f64 = call(&mut host, &mut world, "return math.random()").expect("drawn");
        let mut copy = world.clone();
        let next: f64 = call(&mut host, &mut world, "return math.random()").expect("drawn");
        let copied: f64 = call(&mut host, &mut copy, "return math.random()").expect("drawn");
        assert_eq!(next, copied);
        let saved = world.resource::<Random>().expect("drawn").save(&world);
        let loaded = Random::load(&saved.expect("saved"), &world).expect("loaded");
        assert_eq!(Some(&loaded), world.resource::<Random>());
        for refused in ["", "12", "zzzzzzzzzzzzzzzz", "00000000000000001"] {
            let error = Random::load(refused, &world).expect_err("refused");
            assert_eq!(error.code(), "snapshot.bad", "{refused:?}");
        }
    }

    /// Bounds that aren't whole, past 2^53, or that hold no whole number are refused.
    #[test]
    fn bounds_that_hold_no_whole_number_are_refused() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::seeded(1);
        let refusals = [
            "math.random(0)",
            "math.random(2.5)",
            "math.random(3, 1)",
            "math.random(1, 0 / 0)",
            "math.random(1, math.huge)",
            "math.random(-18014398509481984, 0)",
            "math.random(nil, 3)",
        ];
        for text in refusals {
            let error = call::<()>(&mut host, &mut world, text).expect_err("refused");
            let code = error.downcast_ref::<Error>().map(Error::code);
            assert_eq!(code, Some("script.bad_argument"), "{text}: {error}");
        }
        let wide: f64 = call(
            &mut host,
            &mut world,
            "return math.random(-9007199254740992, 9007199254740992)",
        )
        .expect("drawn");
        assert!(wide.abs() <= WHOLE);
    }
}
