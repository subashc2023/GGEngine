//! The engine's own sounds, embedded: what a theme names `gg:NAME`, and the front end's cues.
//!
//! They're all in D major, so those that overlap agree, and so does music in its key. Their levels
//! are matched to each other, so each plays at its full volume.
//!
//! Each renders once a process, when it's first needed. A run that opens its menus has them
//! rendered on threads of their own ([`warm`]), because they take some 60 ms together.

use std::sync::OnceLock;
use std::thread;

use super::decode::{Decoded, render_text};

/// The focus moved a step. It's the shortest and the quietest, in several takes, because a held
/// direction plays it over and over.
pub(crate) static MOVE: Own = own("move", include_str!("../../assets/front_end/move.sound"));

/// A choice was taken.
pub(crate) static CONFIRM: Own = own(
    "confirm",
    include_str!("../../assets/front_end/confirm.sound"),
);

/// A menu was left for the one before it.
static BACK: Own = own("back", include_str!("../../assets/front_end/back.sound"));

/// A value stepped, as a slider's does.
static CHANGE: Own = own(
    "change",
    include_str!("../../assets/front_end/change.sound"),
);

/// What was asked can't be done.
static DENY: Own = own("deny", include_str!("../../assets/front_end/deny.sound"));

/// The pause menu opens.
pub(crate) static OPEN: Own = own("open", include_str!("../../assets/front_end/open.sound"));

/// The pause menu closes.
pub(crate) static CLOSE: Own = own("close", include_str!("../../assets/front_end/close.sound"));

/// PRESS ANY BUTTON was answered, or play begins.
pub(crate) static START: Own = own("start", include_str!("../../assets/front_end/start.sound"));

/// The GG mark draws. Its accent is 0.9 s in, when the mark is whole.
pub(crate) static STING: Own = own("sting", include_str!("../../assets/front_end/sting.sound"));

pub(crate) static ALL: [&Own; 9] = [
    &MOVE, &CONFIRM, &BACK, &CHANGE, &DENY, &OPEN, &CLOSE, &START, &STING,
];

/// A sound of the engine's own.
pub(crate) struct Own {
    pub(crate) name: &'static str,
    text: &'static str,
    rendered: OnceLock<Decoded>,
}

const fn own(name: &'static str, text: &'static str) -> Own {
    Own {
        name,
        text,
        rendered: OnceLock::new(),
    }
}

impl Own {
    /// The sound, rendered now unless it has been. It waits for a thread that's rendering it.
    pub(crate) fn rendered(&self) -> &Decoded {
        self.rendered.get_or_init(|| {
            let _zone = gg_core::zone!();
            // It reads no file, so a test that renders each says they all do.
            render_text(self.name, self.text).expect("the engine's own sounds render")
        })
    }
}

/// Renders every sound that isn't yet, each on a thread of its own.
///
/// One whose thread can't start renders when it's first needed.
pub(crate) fn warm() {
    for sound in ALL {
        if sound.rendered.get().is_none() {
            let thread = thread::Builder::new().name("gg-own-sounds".to_owned());
            // The thread's handle is let go: whoever needs the sound waits for it.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a sound whose thread can't start renders when first needed"
            )]
            let _ = thread.spawn(|| sound.rendered());
        }
    }
}
