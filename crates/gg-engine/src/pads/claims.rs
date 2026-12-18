//! Which of gilrs's pads GameController reads on macOS, so no pad reports through both.
//!
//! Both see most pads. GameController's wins: it has rumble, and knows the pad's layout. gilrs
//! keeps those GameController doesn't take, such as many generic USB pads.
//!
//! Apple's own answer can't decide it. Before macOS 27.4, `+[GCController supportsHIDDevice:]` says
//! yes to pads GameController never gives (SDL's issue 16519). So pads are matched by what each
//! says of them:
//!
//! 1. By name: each calls a pad by its product's name, or by the start of it.
//! 2. By maker: one of Xbox's, PlayStation's or Nintendo's whose name matches none of gilrs's is
//!    one of the same maker's.
//! 3. By time: one of another maker's whose name matches none is the one that connected nearest it,
//!    within [`WAIT`]. That may hide a pad of gilrs's own, which is the better mistake: a pad that
//!    reports twice does everything twice.
//!
//! gilrs mostly hears of a pad first. So its pad waits [`WAIT`] for GameController's before it
//! shows, and gives way if GameController's comes later still. Elsewhere, each shows at once.

use std::time::{Duration, Instant};

use crate::PadKind;

/// How long a pad of gilrs's waits to show, for GameController to give it. GameController gave pads
/// some 50 ms after they connected where SDL's users logged it.
const WAIT: Duration = if cfg!(target_os = "macos") {
    Duration::from_secs(1)
} else {
    Duration::ZERO
};

#[derive(Debug, Default)]
pub(super) struct Claims {
    /// gilrs's connected pads.
    pads: Vec<Theirs>,
    /// GameController's connected pads.
    #[cfg(target_os = "macos")]
    apples: Vec<Apples>,
}

/// A pad of gilrs's.
#[derive(Debug)]
struct Theirs {
    id: usize,
    name: String,
    kind: PadKind,
    /// When it connected, or GameController last let go of it.
    since: Instant,
    standing: Standing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Waiting,
    Shown,
    /// GameController reads it.
    #[cfg(target_os = "macos")]
    Taken,
}

/// A pad of GameController's.
#[cfg(target_os = "macos")]
#[derive(Debug)]
struct Apples {
    key: u64,
    name: Option<String>,
    kind: PadKind,
    since: Instant,
}

impl Claims {
    /// Pad `id` of gilrs's connected, or was said to again. It shows once it's [`due`](Self::due).
    ///
    /// Returns the pads of gilrs's that showed and no longer may.
    pub(super) fn connected(
        &mut self,
        id: usize,
        name: &str,
        kind: PadKind,
        now: Instant,
    ) -> Vec<usize> {
        // One said to connect again shows again at once, as it had waited.
        let shown = |pad: &Theirs| pad.id == id && pad.standing == Standing::Shown;
        let since = match self.pads.iter().find(|&pad| shown(pad)) {
            Some(pad) => pad.since,
            None => now,
        };
        self.gone(id);
        self.pads.push(Theirs {
            id,
            name: name.to_owned(),
            kind,
            since,
            standing: Standing::Waiting,
        });
        #[cfg(target_os = "macos")]
        {
            self.settle(now)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Vec::new()
        }
    }

    /// Pad `id` of gilrs's disconnected.
    pub(super) fn gone(&mut self, id: usize) {
        self.pads.retain(|pad| pad.id != id);
    }

    /// The next pad of gilrs's that may show from `now` on, with its name and kind. `None` once
    /// each has.
    pub(super) fn due(&mut self, now: Instant) -> Option<(usize, &str, PadKind)> {
        let due = |pad: &&mut Theirs| {
            pad.standing == Standing::Waiting && now.duration_since(pad.since) >= WAIT
        };
        let pad = self.pads.iter_mut().find(due)?;
        pad.standing = Standing::Shown;
        Some((pad.id, &pad.name, pad.kind))
    }

    /// GameController gave pad `key`.
    ///
    /// Returns the pads of gilrs's that showed and no longer may.
    #[cfg(target_os = "macos")]
    pub(super) fn apple_connected(
        &mut self,
        key: u64,
        name: Option<&str>,
        kind: PadKind,
        now: Instant,
    ) -> Vec<usize> {
        self.apples.push(Apples {
            key,
            name: name.map(str::to_owned),
            kind,
            since: now,
        });
        self.settle(now)
    }

    /// GameController's pad `key` disconnected. gilrs's own waits again, as it mostly goes next.
    #[cfg(target_os = "macos")]
    pub(super) fn apple_gone(&mut self, key: u64, now: Instant) {
        self.apples.retain(|apple| apple.key != key);
        self.settle(now);
    }

    /// Decides which pads of gilrs's GameController reads, as the module doc says. Returns those
    /// that showed until now.
    #[cfg(target_os = "macos")]
    fn settle(&mut self, now: Instant) -> Vec<usize> {
        let Self { pads, apples } = self;
        let mut taken = vec![false; pads.len()];
        let mut unmatched = Vec::new();
        for apple in apples.iter() {
            let mut matched = false;
            for (pad, taken) in pads.iter().zip(&mut taken) {
                if (apple.name.as_deref()).is_some_and(|name| alike(name, &pad.name)) {
                    (matched, *taken) = (true, true);
                }
            }
            if !matched {
                unmatched.push(apple);
            }
        }
        // Those of a known maker first, because they're surer.
        unmatched.sort_by_key(|apple| apple.kind == PadKind::Other);
        for apple in unmatched {
            let apart = |pad: &Theirs| {
                let (a, b) = (apple.since, pad.since);
                a.max(b).duration_since(a.min(b))
            };
            let may_be = |pad: &Theirs| match apple.kind {
                PadKind::Other => apart(pad) <= WAIT,
                kind => pad.kind == kind,
            };
            let one = (0..pads.len())
                .filter(|&at| !taken[at] && may_be(&pads[at]))
                .min_by_key(|&at| apart(&pads[at]));
            if let Some(at) = one {
                taken[at] = true;
            }
        }
        let mut gave_way = Vec::new();
        for (pad, taken) in pads.iter_mut().zip(taken) {
            match (pad.standing, taken) {
                (Standing::Shown, true) => {
                    gave_way.push(pad.id);
                    pad.standing = Standing::Taken;
                }
                (Standing::Waiting, true) => pad.standing = Standing::Taken,
                (Standing::Taken, false) => {
                    (pad.standing, pad.since) = (Standing::Waiting, now);
                }
                _ => {}
            }
        }
        gave_way
    }
}

/// Whether two names are one product's: the same in any case, or one the other's start.
#[cfg(target_os = "macos")]
fn alike(a: &str, b: &str) -> bool {
    let starts = |long: &str, short: &str| {
        let start = long.as_bytes().get(..short.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(short.as_bytes()))
    };
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && !b.is_empty() && (starts(a, b) || starts(b, a))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    const NONE: [usize; 0] = [];

    /// The pads of gilrs's that show at `at`, with those that already did left out.
    fn due(claims: &mut Claims, at: Instant) -> Vec<usize> {
        let mut shown = Vec::new();
        while let Some((id, ..)) = claims.due(at) {
            shown.push(id);
        }
        shown
    }

    /// gilrs's pad shows once GameController has had time to give it and didn't.
    #[test]
    fn a_pad_gamecontroller_doesn_t_give_shows_through_gilrs() {
        let t = Instant::now();
        let mut claims = Claims::default();
        let f310 = claims.connected(0, "Gamepad F310", PadKind::Other, t);
        assert_eq!(f310, NONE);
        assert_eq!(due(&mut claims, t), NONE);
        // Another pad of GameController's doesn't hide it.
        let name = Some("DualSense Wireless Controller");
        claims.apple_connected(1, name, PadKind::PlayStation, t);
        assert_eq!(due(&mut claims, t + WAIT), [0]);
        assert_eq!(due(&mut claims, t + WAIT), NONE, "once");
        // Said to connect again, it shows again at once.
        claims.connected(0, "Gamepad F310", PadKind::Other, t + WAIT);
        assert_eq!(due(&mut claims, t + WAIT), [0]);
    }

    /// Whichever of the two hears of a pad first, gilrs's never shows.
    #[test]
    fn a_pad_both_see_never_shows_through_gilrs() {
        let t = Instant::now();
        let later = t + WAIT * 9;
        let pads = [
            ("8BitDo Pro 3", Some("8BitDo Pro 3"), PadKind::Other),
            // By the start of its name, in another case.
            (
                "8BitDo Ultimate 2 Wireless Controller for PC",
                Some("8bitdo Ultimate 2 Wireless"),
                PadKind::Other,
            ),
            // By its maker.
            (
                "Xbox Wireless Controller",
                Some("Controller"),
                PadKind::Xbox,
            ),
            // By when it came, without a name or under another.
            ("NVIDIA SHIELD Controller", None, PadKind::Other),
            ("USB Joystick", Some("Arcade Stick"), PadKind::Other),
        ];
        for (gilrs, apple, kind) in pads {
            let mut claims = Claims::default();
            assert_eq!(claims.connected(4, gilrs, kind, t), NONE);
            assert_eq!(claims.apple_connected(1, apple, kind, t), NONE);
            assert_eq!(due(&mut claims, later), NONE, "{gilrs}, gilrs first");

            let mut claims = Claims::default();
            assert_eq!(claims.apple_connected(1, apple, kind, t), NONE);
            assert_eq!(claims.connected(4, gilrs, kind, t), NONE);
            assert_eq!(due(&mut claims, later), NONE, "{gilrs}, Apple's first");
        }
    }

    /// GameController's pad that comes after gilrs's showed takes its place.
    #[test]
    fn a_pad_gamecontroller_gives_late_is_taken_from_gilrs() {
        let t = Instant::now();
        let mut claims = Claims::default();
        claims.connected(2, "8BitDo Pro 3", PadKind::Other, t);
        assert_eq!(due(&mut claims, t + WAIT), [2]);
        let late = t + WAIT * 5;
        let name = Some("8BitDo Pro 3");
        assert_eq!(claims.apple_connected(1, name, PadKind::Other, late), [2]);
        assert_eq!(due(&mut claims, late + WAIT * 5), NONE);
        // It disconnects from GameController, and from gilrs a moment after.
        claims.apple_gone(1, late);
        assert_eq!(due(&mut claims, late + WAIT / 2), NONE);
        claims.gone(2);
        assert_eq!(due(&mut claims, late + WAIT * 5), NONE);
    }

    /// Two pads of one maker, of which GameController takes one: the other still shows.
    #[test]
    fn a_maker_s_pad_that_gamecontroller_doesn_t_take_shows_beside_one_it_does() {
        let t = Instant::now();
        let sony = PadKind::PlayStation;
        let mut claims = Claims::default();
        claims.connected(0, "PLAYSTATION(R)3 Controller", sony, t);
        let name = "DualSense Wireless Controller";
        // For now the only pad of Sony's that gilrs has.
        claims.apple_connected(1, Some(name), sony, t);
        claims.connected(1, name, sony, t);
        assert_eq!(due(&mut claims, t + WAIT), [0]);
        // Two of one model, both GameController's.
        claims.connected(2, name, sony, t);
        assert_eq!(due(&mut claims, t + WAIT * 5), NONE);
    }
}
