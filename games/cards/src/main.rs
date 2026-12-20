//! cards, a game made with GGEngine: one turn-based card fight.
//!
//! Its start scene holds the fight. Press a card to play it, and End Turn to let the enemy attack:
//! R and a pad's North press that one too. Card effects are in `fight.rs`. As a fight ends, the
//! game sends its entity `FightEnded`, which `scripts/effects.luau` hears and logs.
//!
//! The enemy shows what it will do next turn and varies it: an attack, a big hit or a guard. A
//! Poison card poisons it. A won or lost fight covers the screen, and Play Again starts another.
//!
//! The UI is `ui/fight.ui`, in the colors of `ui/cards.theme`, the project's theme. This code gives
//! it the fight as it stands, each frame. The file moves what changed: a card lifts under the focus
//! and leaves as it's played, the others close up, and a hit jolts who took it.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

mod fight;

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::GameUis;
use gg_engine::prelude::*;

use fight::{Dealt, ENEMY_HP, ENERGY, Fight, Outcome, PLAYER_HP};

/// The event a fight's entity is sent as the fight ends, which the script logs.
#[derive(Reflect)]
struct FightEnded {
    won: bool,
}

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays. `main` runs it, its recordings replay it, and a
/// restart in place builds it again (`App::hot`).
fn app() -> App {
    let app = gg_engine::game!("cards").hot(app);
    app.layer(Game::new()).debug_overlays()
}

/// The game's layer. Its ticks read the UI's presses as the input left them
/// (`World::ui_pressed`), and recordings keep that input.
struct Game {
    /// The ticks, from the load until the run takes them.
    play: Option<Play>,
    ui: Option<GameUi>,
    /// The turn the UI last showed.
    turn: u32,
}

impl Game {
    fn new() -> Self {
        Self {
            play: None,
            ui: None,
            turn: 0,
        }
    }
}

/// The game's ticks: the fight by the UI's presses, then the scripts.
struct Play {
    scripts: Scripts,
}

impl Layer for Game {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Registered first, because the script names the type.
        cx.world_mut().register::<Fight>()?;
        let mut scripts = Scripts::new()?;
        scripts.load_folder(cx, "scripts")?;
        self.play = Some(Play { scripts });
        self.ui = Some(cx.add_ui("fight", "ui/fight.ui")?);
        Ok(())
    }

    /// Loads the start scene, which holds the fight.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    /// Gives the UI the fight, read in place, and draws it.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        let Some(ui) = self.ui else { return };
        let (mut uis, world) = cx.uis_and_world();
        if let Some(fight) = world.query::<&Fight>().next() {
            show(fight, ui, &mut uis);
            // A turn ends with the focus on End Turn. A second press there would waste the next.
            if std::mem::replace(&mut self.turn, fight.turn) != fight.turn {
                // Once the fight is over there's no hand, and Play Again has the focus.
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "once the fight is over there is no hand to focus"
                )]
                let _ = ui.focus_first(&mut uis, "hand");
            }
        }
        ui.draw(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // The UI queues each press as input for the next tick, which reads it.
        if let Some(ui) = self.ui {
            let _ = ui.event(cx, event);
        }
        ControlFlow::Continue(())
    }
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        let pressed = |button: &str| world.ui_pressed("fight", button).is_some();
        let (end_turn, again) = (pressed("end_turn"), pressed("again"));
        // The hand's items are keyed by the cards' IDs.
        let played = world.ui_pressed_item("fight", "card");
        let played: Option<u32> = played.and_then(|(_, key)| key.parse().ok());
        if let Some(fight) = world.query_mut::<&mut Fight>().next() {
            if fight.turn == 0 {
                fight.start();
            }
            if let Some(id) = played {
                fight.play(id);
            }
            if end_turn {
                fight.end_turn();
            }
            if again && fight.outcome != Outcome::Fighting {
                fight.start();
            }
        }
        // Settled each tick, so a fight ended by an edit ends like one played out.
        let ended = world.query_mut::<(Entity, &mut Fight)>().next();
        if let Some((entity, fight)) = ended
            && fight.settle()
        {
            let ended = FightEnded {
                won: fight.outcome == Outcome::Won,
            };
            world
                .send(entity, "FightEnded", &ended)
                .expect("the fight's entity is alive");
        }
        self.scripts.run(world);
    }
}

/// Sets `ui`'s data from `fight`.
fn show(fight: &Fight, ui: GameUi, uis: &mut GameUis<'_>) {
    ui.set(uis, "turn", fight.turn);
    ui.set(uis, "wins", fight.wins);
    ui.set(uis, "losses", fight.losses);
    let outcome = match fight.outcome {
        Outcome::Fighting => "",
        Outcome::Won => "won",
        Outcome::Lost => "lost",
    };
    ui.set(uis, "outcome", outcome);
    ui.set_fmt(uis, "intent", fight.intent);
    ui.set(uis, "enemy_hp", fight.enemy_hp.max(0));
    ui.set(uis, "enemy_most", ENEMY_HP);
    ui.set(uis, "enemy_block", fight.enemy_block);
    ui.set(uis, "poison", fight.enemy_poison);
    ui.set(uis, "energy", fight.energy);
    ui.set(uis, "energy_most", ENERGY);
    ui.set(uis, "hp", fight.player_hp.max(0));
    ui.set(uis, "most", PLAYER_HP);
    ui.set(uis, "block", fight.player_block);
    ui.set(uis, "deck", fight.deck.len());
    ui.set(uis, "discard", fight.discard.len());
    let mut hand = ui.list(uis, "hand");
    for &Dealt { id, card } in &fight.hand {
        let (amount, kind) = card.effect();
        hand.item(id)
            .set("title", card.title())
            .set("amount", amount)
            .set("kind", kind)
            .set("cost", card.cost())
            .set("playable", card.cost() <= fight.energy);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use fight::HAND;

    /// The game's directory.
    fn dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        Context::assert_start_scene_saves(dir(), &mut Game::new());
    }

    /// The fight as its first tick leaves it, shown once, in the project's theme, with the game's
    /// ticks.
    fn started() -> (Context, Game, Ticks) {
        let mut cx = Context::seeded(1).project(dir()).expect("the project");
        let mut game = Game::new();
        game.load(&mut cx).expect("loaded");
        game.try_attach(&mut cx).expect("attached");
        let mut ticks = game.ticks().expect("it ticks");
        cx.tick_with(&mut ticks, Tick { number: 0 });
        game.update(&mut cx, Duration::from_millis(16));
        (cx, game, ticks)
    }

    fn fight(cx: &Context) -> &Fight {
        cx.world().query::<&Fight>().next().expect("a fight")
    }

    /// Focuses `button` and presses it by a key.
    fn press(cx: &mut Context, game: &mut Game, button: &str) {
        let ui = game.ui.expect("the UI");
        ui.focus(cx, button).expect("a button");
        for pressed in [true, false] {
            let enter = Event::Key {
                key: Key::Enter,
                pressed,
                repeat: false,
            };
            let _ = game.event(cx, &enter);
        }
    }

    /// A press of End Turn reaches the tick as input, which ends the turn. The new hand then has
    /// the focus.
    #[test]
    fn a_press_of_end_turn_ends_the_turn() {
        let (mut cx, mut game, mut ticks) = started();
        assert_eq!(fight(&cx).turn, 1, "the fight starts");
        press(&mut cx, &mut game, "end_turn");
        cx.tick_with(&mut ticks, Tick { number: 1 });
        assert_eq!(fight(&cx).turn, 2);
        cx.tick_with(&mut ticks, Tick { number: 2 });
        assert_eq!(fight(&cx).turn, 2, "a press ends one turn");
        for _ in 0..2 {
            game.update(&mut cx, Duration::from_millis(16));
        }
        let focused = game.ui.expect("the UI").focused(&mut cx);
        let focused = focused.expect("a button");
        assert!(focused.starts_with("card:"), "{focused}");
    }

    /// A press of a card in the hand plays that card, whatever its place.
    #[test]
    fn a_press_of_a_card_plays_it() {
        let (mut cx, mut game, mut ticks) = started();
        let Dealt { id, card } = fight(&cx).hand[2];
        press(&mut cx, &mut game, &format!("card:{id}"));
        cx.tick_with(&mut ticks, Tick { number: 1 });
        let fight = fight(&cx);
        assert_eq!(fight.discard, [Dealt { id, card }]);
        assert_eq!(fight.hand.len(), HAND - 1);
    }

    /// The hand shows navigation and confirm prompts and moves focus with W/A/S/D.
    #[test]
    fn hand_navigation_uses_wasd_and_shows_prompts() {
        let (mut cx, mut game, _) = started();
        let ui = game.ui.expect("the UI");
        for name in ["prompt_move", "prompt_confirm"] {
            let rect = ui
                .rect(&mut cx, name)
                .unwrap_or_else(|| panic!("{name} shows"));
            assert!(rect.size.x > 0.0 && rect.size.y > 0.0, "{name}: {rect:?}");
        }
        let first = ui.focused(&mut cx).expect("a focused card").to_owned();
        assert!(first.starts_with("card:"), "{first}");
        for pressed in [true, false] {
            let key = Event::Key {
                key: Key::KeyD,
                pressed,
                repeat: false,
            };
            let _ = game.event(&mut cx, &key);
        }
        game.update(&mut cx, Duration::from_millis(16));
        let second = ui.focused(&mut cx).expect("next focused card").to_owned();
        assert!(
            second.starts_with("card:") && second != first,
            "{first} -> {second}"
        );
    }
}
