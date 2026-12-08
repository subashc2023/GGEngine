//! What a game's ticks ask of the run that plays them: to write the scripts' saves, to quit, and to
//! take the player elsewhere behind the [front end](crate::FrontEnd)'s fade.
//!
//! The run does it once the tick has run and no rollback can take it back
//! ([`Context::follow_asks`]). It's output, like a sound.
//!
//! [`Context::follow_asks`]: crate::Context::follow_asks

use crate::World;

/// What the ticks asked since it was last taken.
///
/// It's a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it, because it never feeds the world.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Asks {
    pub(crate) save: bool,
    pub(crate) quit: bool,
    /// Where the player is taken, and the world's count of scenes as it was asked. One asked in a
    /// level that another has since replaced is stale: a level may ask at every tick until it goes.
    pub(crate) goes: Option<(u64, Goes)>,
    /// What [`Context::set_unsaved`](crate::Context::set_unsaved) is to say.
    pub(crate) unsaved: Option<bool>,
    /// The scenes of the levels to unlock, each once.
    pub(crate) unlocks: Vec<String>,
}

/// The most levels that are unlocked at once. The rest are left out, so that a mod can't fill the
/// run's memory.
const MOST_UNLOCKS: usize = 256;

/// Where the player is taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Goes {
    /// To the scene at this path from the asset root.
    Level(String),
    /// To the start of the scene there is.
    Restart,
    Menu,
    Credits,
}

impl World {
    pub(crate) fn asks(&mut self) -> &mut Asks {
        if self.resource::<Asks>().is_none() {
            self.insert_resource(Asks::default());
        }
        self.resource_mut().expect("inserted")
    }

    /// Takes what the ticks asked since the last time.
    pub(crate) fn take_asks(&mut self) -> Asks {
        self.resource_mut::<Asks>()
            .map_or_else(Asks::default, std::mem::take)
    }

    /// Takes the player to the level at `scene`, its path from the asset root, such as the next
    /// one.
    ///
    /// The [front end](crate::FrontEnd) does it as its menus do: the picture fades out, the level
    /// loads in the dark, and it starts as it's seen. Meanwhile the world there is plays on until
    /// it's dark. In a run without a front end, or whose front end sleeps, the change comes at
    /// once.
    ///
    /// Either way the change is input for a later tick
    /// ([`Event::OpenScene`](crate::Event::OpenScene)), and recordings hold it.
    /// [`change_scene`](Self::change_scene) changes the scene as the tick ends, with no fade.
    ///
    /// - The tick's last ask counts, of this and the three below. A player who is already on the
    ///   way elsewhere, or in the menus, stays on it. One asked as the game pauses waits for its
    ///   end.
    /// - In a session the run that has the world asks, a host or a server, and only its player sees
    ///   the fade. With rollback, it waits until the tick is final.
    pub fn open_level(&mut self, scene: &str) {
        self.ask_to_go(Goes::Level(scene.to_owned()));
    }

    fn ask_to_go(&mut self, goes: Goes) {
        let scenes = self.scene_changes();
        self.asks().goes = Some((scenes, goes));
    }

    /// Plays the level there is from its start, like [`open_level`](Self::open_level) of its own
    /// scene, as after the player died.
    pub fn restart_level(&mut self) {
        self.ask_to_go(Goes::Restart);
    }

    /// Takes the player to the [front end](crate::FrontEnd)'s main menu, and out of a lockstep
    /// session.
    ///
    /// Where the menus don't show, it opens the scene behind them. A server's clients stay, and
    /// follow its world.
    pub fn leave_level(&mut self) {
        self.ask_to_go(Goes::Menu);
    }

    /// Rolls the [front end](crate::FrontEnd)'s credits, which lead to its main menu, as a game
    /// ends. It's otherwise like [`leave_level`](Self::leave_level).
    pub fn roll_credits(&mut self) {
        self.ask_to_go(Goes::Credits);
    }

    /// Unlocks the [locked](crate::Level::locked) level at `scene`, its path from the asset root,
    /// for the player's later runs too.
    ///
    /// Reaching a level unlocks it, so this is for one that the player may choose in the menus
    /// before that. At another scene, it does nothing. A tick unlocks at most 256.
    ///
    /// It's the player's progress, not the world's: no tick reads it. In a session, only the run
    /// that has the world keeps it, a host or a server whose menus are open.
    pub fn unlock_level(&mut self, scene: &str) {
        let unlocks = &mut self.asks().unlocks;
        if unlocks.len() < MOST_UNLOCKS && !unlocks.iter().any(|other| other == scene) {
            unlocks.push(scene.to_owned());
        }
    }

    /// Says whether leaving the level now would lose something the player did, like
    /// [`Context::set_unsaved`](crate::Context::set_unsaved).
    pub fn set_unsaved(&mut self, unsaved: bool) {
        self.asks().unsaved = Some(unsaved);
    }
}
