//! The mods probe: what a data stage of many recipes costs, and what a hook costs at factory scale.
//! The deadline probe: what a mod's deadline costs its calls.
//!
//! Run them in release, where their numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-engine --lib mods_probe -- --ignored --nocapture
//! cargo test --release -p gg-engine --lib deadline_probe -- --ignored --nocapture
//! ```
//!
//! The mods probe reports:
//!
//! - mods' load, data stage included, of 1,000 and 4,000 recipes written out as a mod writes them;
//! - a tick of machines crafting a recipe of one tick's time, so each machine crafts each tick, for
//!   10,000 to 640,000 crafts a second. The tick's machines alone, then its mods' `crafted` hook,
//!   against the flagship's 8 ms, mean and most, and a hook's cost a craft.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use crate::grant::Grant;
use crate::{Context, GameMod, Machine, Mods, Tick, WorldInput, step_machines};

/// Times a load is measured.
const LOADS: usize = 5;
/// Ticks before measuring, and measured.
const WARM_UP: u64 = 64;
const MEASURED: u64 = 256;

/// A mod of game `Probe` with a data stage and, if `hook`, a script counting crafts.
fn manifest(hook: bool) -> String {
    let scripts = if hook {
        "scripts: [\"control.luau\"]"
    } else {
        ""
    };
    format!(
        "(name: \"probe\", version: \"1.0.0\", game: \"Probe\", capabilities: [\"read:Machine\"], \
         data: [\"data.luau\"], {scripts})"
    )
}

/// Data of `recipes` recipes, each turning two of the items before it into one of its own, and a
/// machine crafting each tenth of them, as a mod writes it out.
fn data(recipes: usize) -> String {
    let mut text = String::from("data.extend({\n");
    for at in 0..recipes {
        let _ = writeln!(
            text,
            "    {{ type = \"item\", name = \"item {at}\", color = vector.create(0.5, 0.5, 0.5) }},"
        );
        let inputs = if at < 2 {
            String::new()
        } else {
            format!(
                ", inputs = {{ [\"item {}\"] = 1, [\"item {}\"] = 2 }}",
                at - 1,
                at - 2
            )
        };
        let _ = writeln!(
            text,
            "    {{ type = \"recipe\", name = \"recipe {at}\", time = 0.015625{inputs}, \
             outputs = {{ [\"item {at}\"] = 1 }} }},"
        );
    }
    for at in 0..recipes / 10 {
        let crafts: Vec<String> = (at * 10..at * 10 + 10)
            .map(|recipe| format!("\"recipe {recipe}\""))
            .collect();
        let _ = writeln!(
            text,
            "    {{ type = \"machine\", name = \"machine {at}\", speed = 1, power = 0, \
             recipes = {{ {} }} }},",
            crafts.join(", ")
        );
    }
    text.push_str("})\n");
    text
}

/// Counts each machine's crafts, riding on it.
const CONTROL: &str = "local Heard = gg.declare(\"Heard\", { crafts = 0 }, { on = \"Machine\" })\n\
    function Heard.crafted(entity)\n\
        entity[Heard.crafts] += 1\n\
    end\n\
    return Heard\n";

/// A context of game `Probe`, its machines' type registered.
fn context() -> Context {
    let mut cx = Context::seeded(1);
    cx.script.mods.game = "Probe".to_owned();
    cx.world_mut().register::<Machine>().expect("described");
    cx
}

/// Milliseconds of `time`.
fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn mods_probe() {
    println!("loads, of {LOADS}; times in ms");
    println!(
        "{:>8} {:>9} {:>7} {:>7}",
        "recipes", "text KiB", "mean", "most"
    );
    for recipes in [1_000, 4_000] {
        let (manifest, data) = (manifest(false), data(recipes));
        let mut times = Vec::new();
        for _ in 0..LOADS {
            let mut cx = context();
            let own = GameMod {
                manifest: &manifest,
                files: &[("data.luau", &data)],
            };
            let start = Instant::now();
            let mods = Mods::load_with(&mut cx, Grant::all(), &[own]);
            times.push(start.elapsed());
            assert_eq!(
                mods.data().len(),
                recipes * 2 + recipes / 10,
                "the data froze"
            );
        }
        let mean = times.iter().sum::<Duration>() / LOADS as u32;
        let most = times.iter().max().expect("loads");
        println!(
            "{recipes:>8} {:>9.0} {:>7.2} {:>7.2}",
            data.len() as f64 / 1024.0,
            ms(mean),
            ms(*most)
        );
    }

    println!();
    println!("ticks: {WARM_UP} warm, {MEASURED} measured; times in ms, a craft's hook in ns");
    println!(
        "{:>9} {:>9} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "machines", "crafts/s", "step", "hooks", "most", "of 8 ms", "ns/craft"
    );
    let (manifest, data) = (manifest(true), data(10));
    for machines in [157_u64, 1_000, 10_000] {
        let mut cx = context();
        let own = GameMod {
            manifest: &manifest,
            files: &[("data.luau", &data), ("control.luau", CONTROL)],
        };
        let mut mods = Mods::load_with(&mut cx, Grant::all(), &[own]);
        let data = mods.data();
        for _ in 0..machines {
            cx.world_mut().spawn(Machine {
                kind: "machine 0".to_owned(),
                recipe: "recipe 0".to_owned(),
                ..Machine::default()
            });
        }
        let (mut stepped, mut hooked, mut most) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        for number in 0..WARM_UP + MEASURED {
            let tick = Tick { number };
            let world = cx.world_mut();
            world.start_tick(tick);
            let start = Instant::now();
            step_machines(world, tick, &data);
            let step = start.elapsed();
            let start = Instant::now();
            mods.run(world);
            let hooks = start.elapsed();
            if number >= WARM_UP {
                stepped += step;
                hooked += hooks;
                most = most.max(step + hooks);
            }
        }
        let made: u32 = (cx.world().query::<&Machine>())
            .map(|machine| machine.made)
            .sum();
        assert!(
            made as u64 >= machines * (WARM_UP + MEASURED - 2),
            "each crafts each tick"
        );
        let per_tick = |time: Duration| ms(time) / MEASURED as f64;
        println!(
            "{machines:>9} {:>9} {:>8.3} {:>8.3} {:>8.3} {:>7.1}% {:>8.0}",
            machines * 64,
            per_tick(stepped),
            per_tick(hooked),
            ms(most),
            per_tick(stepped + hooked) / 8.0 * 100.0,
            hooked.as_nanos() as f64 / (machines * MEASURED) as f64
        );
    }
}

/// Prints what a mod's tick of cheap calls costs with its deadline, beside one without it, whose
/// calls read no clock. Each loop is most of a budget. The two take turns, and each time is the
/// least of many, because others' work on the machine only slows a run.
#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn deadline_probe() {
    const RUNS: usize = 100;
    println!("a tick's calls, least of {RUNS}; times in ms");
    println!(
        "{:>24} {:>8} {:>8} {:>7}",
        "calls", "without", "with", "more"
    );
    for (name, turns, call) in [
        ("none, an empty loop", 900_000, ""),
        ("a field read and written", 200_000, "entity[Busy.n] += 1"),
        ("gg.alive", 200_000, "local a = gg.alive(entity)"),
        ("math.sin", 200_000, "local x = math.sin(1)"),
        ("bit32.band", 100_000, "local x = bit32.band(i, 7)"),
        ("string.byte", 100_000, "local b = string.byte(\"a\")"),
    ] {
        let manifest = "(name: \"busy\", version: \"1.0.0\", game: \"Probe\", \
                        capabilities: [], scripts: [\"busy.luau\"])";
        let script = format!(
            "local Busy = gg.declare(\"Busy\", {{ n = 0 }})\n\
             function Busy.tick(entity, dt)\n\
             for i = 1, {turns} do {call} end\n\
             end\n\
             return Busy\n"
        );
        let mut runs = [None, Some(super::DEADLINE)].map(|deadline| {
            let mut cx = context();
            let own = GameMod {
                manifest,
                files: &[("busy.luau", &script)],
            };
            let mods = Mods::load_with(&mut cx, Grant::all(), &[own]);
            cx.script.mods.limit_deadline(deadline);
            let busy = cx.world_mut().spawn(());
            (cx.world_mut().add_default(busy, "Busy")).expect("added");
            (cx, mods, f64::MAX)
        });
        let logged = crate::testing::logged();
        for _ in 0..RUNS {
            for (cx, mods, least) in &mut runs {
                let start = Instant::now();
                mods.run(cx.world_mut());
                *least = least.min(ms(start.elapsed()));
            }
        }
        assert_eq!(logged.codes.try_iter().count(), 0, "{name}: each tick ends");
        let [without, with] = runs.map(|(_, _, least)| least);
        println!(
            "{name:>24} {without:>8.3} {with:>8.3} {:>6.1}%",
            (with / without - 1.0) * 100.0
        );
    }
}
