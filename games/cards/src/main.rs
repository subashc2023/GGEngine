//! cards, a game made with GGEngine: one turn-based card fight.
//!
//! Its start scene holds the fight. The UI is `ui/fight.ui`. Click a card to play it, and End Turn
//! to let the enemy attack. Card effects are in `fight.rs`. As a fight ends, the game sends its
//! entity `FightEnded`, which `scripts/effects.luau` hears and logs.
//!
//! The enemy shows what it will do next turn and varies it: an attack, a big hit or a guard. A
//! Poison card poisons it. A hovered card you can pay for lifts, and the enemy's panel shakes when
//! hit. Both are UI offsets: a UI offset moves what draws without moving the layout. A won or lost
//! fight covers the hand and End Turn with its screen. Its Play Again button starts a fresh fight.

// A build without `dev`, as it ships, opens no console window on Windows. Its JSON log still
// records the run. What it prints still reaches a process it's piped to, such as a tool or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]

mod fight;

use std::ops::ControlFlow;
use std::process::ExitCode;

use gg_engine::prelude::*;

use fight::{Fight, HAND, Outcome};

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
    let app = App::new("cards")
        .project(env!("CARGO_MANIFEST_DIR"))
        .source(env!("GG_SOURCE"))
        .hot(app);
    app.layer(Game::new()).debug_overlays()
}

/// The card buttons' names, by hand slot.
const CARDS: [&str; HAND] = ["card0", "card1", "card2", "card3", "card4", "card5"];

/// The invisible buttons that keep each slot's place under the cursor while its card is lifted.
/// They stop the lift from letting go of the card.
const SLOTS: [&str; HAND] = ["slot0", "slot1", "slot2", "slot3", "slot4", "slot5"];

/// How far a hovered card lifts, in canvas units.
const LIFT: f32 = 36.0;

/// The enemy's shake when hit: how long it lasts and how long each side's turn of it lasts, in
/// seconds, then how far it first swings, in canvas units.
const SHAKE: f32 = 0.35;
const SHAKE_STEP: f32 = 0.05;
const SWAY: f32 = 20.0;

/// The game's layer. Its ticks read the UI's presses as the input left them
/// (`World::ui_pressed`), and recordings keep that input.
struct Game {
    scripts: Scripts,
    ui: Option<GameUi>,
    /// The enemy's health in the last frame, to tell a hit.
    enemy_was: Option<i32>,
    /// Seconds of shaking left.
    shake: f32,
    /// Whether the last frame showed a result screen.
    was_over: bool,
}

impl Game {
    fn new() -> Self {
        Self {
            scripts: Scripts::new().expect("Luau starts"),
            ui: None,
            enemy_was: None,
            shake: 0.0,
            was_over: false,
        }
    }
}

impl Layer for Game {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        // Registered first, because the script names the type.
        cx.world_mut().register::<Fight>()?;
        self.scripts.load_folder(cx, "scripts")?;
        self.ui = Some(cx.add_ui("fight", "ui/fight.ui")?);
        Ok(())
    }

    /// Loads the start scene, which holds the fight.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    fn tick(&mut self, world: &mut World, _: Tick) {
        let pressed = |button: &str| world.ui_pressed("fight", button).is_some();
        let end_turn = pressed("end_turn");
        let again = pressed("again_win") || pressed("again_lose");
        let played = CARDS.iter().position(|card| pressed(card));
        if let Some(fight) = world.query_mut::<&mut Fight>().next() {
            if fight.turn == 0 {
                fight.start();
            }
            if let Some(slot) = played {
                fight.play(slot);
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

    /// Sets the UI from the fight, read in place, and draws it. A node the UI lacks warns once,
    /// by itself, so the sets' errors are dropped.
    fn update(&mut self, cx: &mut Context, dt: std::time::Duration) {
        let Some(ui) = self.ui else {
            return;
        };
        let (mut uis, world) = cx.uis_and_world();
        let Some(fight) = world.query::<&Fight>().next() else {
            ui.draw(cx);
            return;
        };
        if self.enemy_was.is_some_and(|was| fight.enemy_hp < was) {
            self.shake = SHAKE;
        }
        self.enemy_was = Some(fight.enemy_hp);
        self.shake = (self.shake - dt.as_secs_f32()).max(0.0);
        // Left, right, left..., each swing smaller, then still.
        let step = (self.shake / SHAKE_STEP) as u32;
        let sway = self.shake / SHAKE * SWAY;
        let sway = if step.is_multiple_of(2) { -sway } else { sway };
        {
            let cx = &mut uis;
            let _ = ui.set_offset(cx, "enemy_panel", Vec2::new(sway, 0.0));
            let _ = if fight.enemy_block > 0 {
                ui.set_text_fmt(
                    cx,
                    "enemy",
                    format_args!(
                        "ENEMY  {} HP   BLOCK {}",
                        fight.enemy_hp.max(0),
                        fight.enemy_block
                    ),
                )
            } else {
                ui.set_text_fmt(
                    cx,
                    "enemy",
                    format_args!("ENEMY  {} HP", fight.enemy_hp.max(0)),
                )
            };
            let _ = ui.set_text_fmt(cx, "intent", format_args!("NEXT TURN: {}", fight.intent));
            let _ = ui.set_visible(cx, "poison", fight.enemy_poison > 0);
            let _ = ui.set_text_fmt(cx, "poison", format_args!("POISON {}", fight.enemy_poison));
            let _ = ui.set_text_fmt(
                cx,
                "log",
                format_args!(
                    "TURN {}   WINS {}   LOSSES {}",
                    fight.turn, fight.wins, fight.losses
                ),
            );
            let _ = ui.set_text_fmt(
                cx,
                "player",
                format_args!(
                    "YOU  {} HP   BLOCK {}",
                    fight.player_hp.max(0),
                    fight.player_block
                ),
            );
            let _ = ui.set_text_fmt(cx, "energy", format_args!("ENERGY {}", fight.energy));
            let _ = ui.set_text_fmt(
                cx,
                "piles",
                format_args!(
                    "DECK {}   DISCARD {}",
                    fight.deck.len(),
                    fight.discard.len()
                ),
            );
            let hovered = ui.hovered(cx);
            let over = fight.outcome != Outcome::Fighting;
            let _ = ui.set_visible(cx, "victory", fight.outcome == Outcome::Won);
            let _ = ui.set_visible(cx, "defeat", fight.outcome == Outcome::Lost);
            if over && !self.was_over {
                let _ = ui.set_focus(
                    cx,
                    if fight.outcome == Outcome::Won {
                        "again_win"
                    } else {
                        "again_lose"
                    },
                );
            }
            self.was_over = over;
            for (slot, name) in CARDS.iter().enumerate() {
                let card = fight.hand.get(slot).copied();
                // A card the player can't pay for stays down. A card under a result screen isn't
                // hovered.
                let affordable = card.is_some_and(|card| card.cost() <= fight.energy);
                let over_it = hovered
                    .as_deref()
                    .is_some_and(|hovered| hovered == *name || hovered == SLOTS[slot]);
                let lift = if affordable && over_it { LIFT } else { 0.0 };
                let _ = ui.set_offset(cx, name, Vec2::new(0.0, -lift));
                let _ = ui.set_visible(cx, SLOTS[slot], card.is_some());
                let _ = ui.set_visible(cx, name, card.is_some());
                if let Some(card) = card {
                    let _ = ui.set_text_fmt(cx, name, card);
                    let _ = ui.set_disabled(cx, name, !affordable);
                }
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

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::*;

    /// The game's directory.
    fn dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// The start scene saves to its own bytes, so a `gg scene save` changes only what was edited.
    #[test]
    fn the_scene_saves_as_it_is() {
        let mut cx = Context::seeded(1).root(dir());
        Game::new().load(&mut cx).expect("loaded");
        let path = dir().join("scenes/main.ron");
        let text = std::fs::read_to_string(&path).expect("the scene");
        let roots = cx.load_scene_file(path).expect("the scene loads");
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text);
    }

    /// A press of End Turn reaches the tick as input, which ends the turn.
    #[test]
    fn a_press_of_end_turn_ends_the_turn() {
        let mut cx = Context::seeded(1).project(dir()).expect("the project");
        let mut game = Game::new();
        game.load(&mut cx).expect("loaded");
        game.try_attach(&mut cx).expect("attached");
        cx.tick_layer(&mut game, Tick { number: 0 });
        let turn = |cx: &Context| cx.world().query::<&Fight>().next().expect("a fight").turn;
        assert_eq!(turn(&cx), 1, "the fight starts");
        game.update(&mut cx, Duration::from_millis(16));
        let ui = game.ui.expect("the UI");
        ui.set_focus(&mut cx, "end_turn").expect("a button");
        for pressed in [true, false] {
            let enter = Event::Key {
                key: Key::Enter,
                pressed,
                repeat: false,
            };
            let _ = game.event(&mut cx, &enter);
        }
        cx.tick_layer(&mut game, Tick { number: 1 });
        assert_eq!(turn(&cx), 2);
        cx.tick_layer(&mut game, Tick { number: 2 });
        assert_eq!(turn(&cx), 2, "a press ends one turn");
    }
}
