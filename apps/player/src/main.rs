//! The reference player: it runs a game's package without the game's code.
//!
//! `tools/cook` writes the package. The start scene, actions, UIs, Luau scripts, sounds, music, prefabs,
//! animation, navigation, physics and camera rigs run, like the showcase's do. The player is also
//! the reference for a game's own player.
//!
//! The package is the one `--package` names, else `<executable>.ggpk` beside the executable
//! (`gg-player.ggpk` as built). The player's saves and mods are kept by the package's name, so each
//! game it runs keeps its own (`App::from_package`).

// Release and shipping builds show no console on Windows. The JSON log still records the run, and
// output piped to another process still arrives.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::prelude::*;

fn main() -> ExitCode {
    gg_engine::run(
        App::new("Player")
            .from_package()
            .bounce_light()
            .layer(Player::default()),
    )
}

/// The player's layer.
///
/// It adds the package's `sounds` and `music` folders under the asset root, as `gg new`'s games
/// name them, so scripts play them by name. It adds every prefab the package holds before the
/// scripts load, so scripts spawn prefabs no scene names, by path or ID. Scripts load in path
/// order, and a file that declares no component is a module. The layer has no panels and no
/// components of a game's own, so a scene that names a component no script declares doesn't
/// load. A failure ends the run.
#[derive(Default)]
struct Player {
    actions: ActionFile,
    uis: UiFolder,
    /// The ticks, from the load until the run takes them.
    play: Option<Play>,
}

/// The package's ticks: the scripts, then the engine's steps.
struct Play {
    scripts: Scripts,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        // A tick a scene's `Rewind` plays back is the past's: nothing else runs.
        if step_rewind(world) {
            return;
        }
        self.scripts.run(world);
        step_animation(world);
        step_navigation(world);
        step_physics(world);
        step_cameras(world);
    }
}

impl Layer for Player {
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        if let Some(root) = cx.asset_root().map(std::path::Path::to_owned) {
            self.actions = cx.load_actions(root.join("actions.ron"))?;
            self.uis = cx.add_uis(root.join("ui"))?;
            cx.add_sounds(root.join("sounds"))?;
            cx.add_music_folder(root.join("music"))?;
            cx.add_prefabs(&root)?;
        }
        let mut scripts = Scripts::new()?;
        let files = cx.package_files().into_iter();
        // A `.d.luau` file declares types for luau-lsp, such as `gg types --luau` writes: no script.
        let luau = files.filter(|path| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_ascii_lowercase());
            name.is_some_and(|name| name.ends_with(".luau") && !name.ends_with(".d.luau"))
        });
        // A file that declares no component is a module, such as one a script requires.
        scripts.load_files(cx, luau)?;
        self.play = Some(Play { scripts });
        Ok(())
    }

    fn attach(&mut self, cx: &mut Context) {
        if let Err(error) = cx.load_start_scene() {
            cx.fail(error);
        }
    }

    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        self.actions.look(cx, |_| {});
        self.uis.draw(cx);
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        self.uis.event(cx, event);
        self.actions.event_shared(cx, event, |_| {});
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gg_engine::reflect::Value;

    use super::*;

    #[test]
    fn scripts_see_the_games_actions_and_uis() {
        let root = std::env::temp_dir().join(format!("gg-player-controls-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("ui")).unwrap();
        let actions = r#"[(name: "Jump", kind: button, bindings: [[key("Space")]])]"#;
        fs::write(root.join("actions.ron"), actions).unwrap();
        fs::write(root.join("ui/hud.ui"), r#"text score "0""#).unwrap();
        let mut cx = Context::seeded(1).root(&root);
        let mut player = Player::default();
        player.load(&mut cx).unwrap();
        assert!(player.uis.named("hud").is_some());
        assert_eq!(player.actions().bindings[0].0, "Jump");
        let press = Event::Key {
            key: Key::Space,
            pressed: true,
            repeat: false,
        };
        let _ = player.event(&mut cx, &press);
        cx.tick_with(&mut player.ticks().unwrap(), Tick { number: 0 });
        assert!(cx.world().action_state(0, ActionName::new("Jump")).held());
        fs::remove_dir_all(root).unwrap();
    }

    /// A script spawns a prefab that the player's load added and no scene names.
    ///
    /// The context reads the asset root from the disk, as a run reads it from the package.
    #[test]
    fn a_script_spawns_a_prefab_no_scene_names() {
        let root = std::env::temp_dir().join(format!("gg-player-prefabs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("prefabs/enemies")).expect("a directory");
        let foe = "(entities: {\"0000000000000c01\": (Name: (\"Foe\"))})\n";
        fs::write(root.join("prefabs/enemies/foe.prefab"), foe).expect("written");
        let spawner = "local Spawner = gg.declare(\"Spawner\", { made = 0 })\n\
            function Spawner.tick(entity)\n\
                local foe = gg.spawn({}, { prefab = \"prefabs/enemies/foe.prefab\" })\n\
                entity[Spawner.made] = if gg.alive(foe) then 1 else 0\n\
            end\n\
            return Spawner\n";
        fs::write(root.join("spawner.luau"), spawner).expect("written");
        let mut cx = Context::seeded(1).root(&root);
        let mut player = Player::default();
        player.load(&mut cx).expect("loaded");
        let mut play = player.play.take().expect("loaded");
        (play.scripts)
            .load(&mut cx, "spawner.luau")
            .expect("the script loads");
        let world = cx.world_mut();
        let spawning = world.spawn(());
        world.add_default(spawning, "Spawner").expect("added");
        play.tick(world, Tick { number: 0 });
        let made = world
            .get_field(spawning, "Spawner", "made")
            .expect("a field");
        assert_eq!(made, Value::F64(1.0), "the script spawned the prefab");
        let _ = fs::remove_dir_all(&root);
    }
}
