//! What each cut sprite's frame before drew, for its motion and TAA ([`CutBefore`]).

use gg_core::math::{DVec3, Mat4, Vec2};
use gg_renderer::{CutBefore, Sprite, Texture};

/// Frames a cut sprite's changed texels take each frame fast after its texture or rectangle
/// changes, as a flipbook's new cell. TAA takes at least half of each such frame, so 6 leave under
/// 2% of the old cell.
const CHANGING: u8 = 6;

/// What a frame drew of an entity's cut sprite.
#[derive(Clone, Copy)]
struct Drawn {
    /// Its entity's ID.
    id: u64,
    /// The transform it drew by, from that frame's origin.
    at: Mat4,
    shown: (Option<Texture>, [Vec2; 2]),
    /// What it showed before its texture or rectangle last changed, and the frames drawn since,
    /// [`CHANGING`] at most.
    before: (Option<Texture>, [Vec2; 2]),
    since: u8,
    /// Whether its ID drew another cut sprite in the frame.
    shared: bool,
}

/// The cut sprites the last frame drew, by entity, and the frame's origin and world.
///
/// An ID that drew more than one cut sprite in a frame, as a belt's items, has none kept: its
/// sprites can't be told apart. It allocates nothing once its lists have grown.
#[derive(Default)]
pub(crate) struct History {
    /// Sorted by ID, each ID once.
    last: Vec<Drawn>,
    /// The last frame's origin and world serial; `None` before any frame.
    drawn_in: Option<(DVec3, u64)>,
    /// This frame's, as it's found; then the last frame's list's memory.
    now: Vec<Drawn>,
    /// Each of this frame's sprites' frame before, in the order drawn.
    befores: Vec<Option<CutBefore>>,
}

impl History {
    /// Finds the frame before of each of `cut`, this frame's cut sprites drawn from `origin` in
    /// world `serial`, and keeps them for the next frame. They're found by ID.
    ///
    /// A sprite has none if no frame drew its ID before, its ID draws more than one, or the world
    /// was replaced. The frame before's transform is moved to this frame's origin. Its shown
    /// texture and rectangle are those of before its latest change for [`CHANGING`] frames after,
    /// else its own.
    pub(crate) fn find(
        &mut self,
        cut: &[(Mat4, Sprite, u64)],
        origin: DVec3,
        serial: u64,
    ) -> &mut Vec<Option<CutBefore>> {
        let last_origin = match self.drawn_in {
            Some((last_origin, last_serial)) if last_serial == serial => Some(last_origin),
            _ => None,
        };
        self.drawn_in = Some((origin, serial));
        if last_origin.is_none() {
            self.last.clear();
        }
        self.now.clear();
        self.now.extend(cut.iter().map(|&(at, sprite, id)| {
            let shown = (sprite.texture, sprite.rect);
            Drawn {
                id,
                at,
                shown,
                before: shown,
                since: CHANGING,
                shared: false,
            }
        }));
        self.now.sort_unstable_by_key(|drawn| drawn.id);
        for at in 1..self.now.len() {
            if self.now[at - 1].id == self.now[at].id {
                (self.now[at - 1].shared, self.now[at].shared) = (true, true);
            }
        }
        self.befores.clear();
        for &(_, sprite, id) in cut {
            let now = self.now.partition_point(|drawn| drawn.id < id);
            let last = self.last.binary_search_by_key(&id, |drawn| drawn.id);
            let (Ok(last), Some(last_origin), false) = (last, last_origin, self.now[now].shared)
            else {
                self.befores.push(None);
                continue;
            };
            let was = self.last[last];
            let shown = (sprite.texture, sprite.rect);
            let (before, since) = if was.shown == shown {
                (was.before, was.since.saturating_add(1).min(CHANGING))
            } else {
                (was.shown, 0)
            };
            let drawn = &mut self.now[now];
            (drawn.before, drawn.since) = (before, since);
            let mut transform = was.at;
            transform.w_axis += (last_origin - origin).as_vec3().extend(0.0);
            let shown = if since < CHANGING { before } else { shown };
            self.befores.push(Some(CutBefore { transform, shown }));
        }
        // Only IDs drawn once are kept.
        self.now.retain(|drawn| !drawn.shared);
        std::mem::swap(&mut self.last, &mut self.now);
        &mut self.befores
    }
}

#[cfg(test)]
impl History {
    /// Where each of its lists is and its room. The two lists of drawn sprites trade places each
    /// frame, so they come in address order.
    pub(crate) fn held(&self) -> [(usize, usize); 3] {
        let mut drawn = [
            (self.last.as_ptr().addr(), self.last.capacity()),
            (self.now.as_ptr().addr(), self.now.capacity()),
        ];
        drawn.sort_unstable();
        let befores = (self.befores.as_ptr().addr(), self.befores.capacity());
        [drawn[0], drawn[1], befores]
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec3;

    use super::*;

    fn cell(column: f32) -> [Vec2; 2] {
        [
            Vec2::new(column / 4.0, 0.0),
            Vec2::new((column + 1.0) / 4.0, 1.0),
        ]
    }

    fn walker(x: f32, column: f32) -> (Mat4, Sprite, u64) {
        let sprite = Sprite {
            rect: cell(column),
            cutoff: Some(0.5),
            ..Sprite::default()
        };
        (Mat4::from_translation(Vec3::new(x, 0.0, 0.0)), sprite, 7)
    }

    /// A cut sprite's frame before is where the last frame drew it, from this frame's origin, and
    /// what it shows; none the first frame it's drawn, or after the world is replaced.
    #[test]
    fn a_cut_sprites_frame_before_is_where_the_last_frame_drew_it() {
        let mut history = History::default();
        let first = history.find(&[walker(1.0, 0.0)], DVec3::ZERO, 1).clone();
        assert_eq!(first, [None], "nothing drew it before");
        // The origin moved 10 along X: the last frame's 1 is this one's -9.
        let origin = DVec3::new(10.0, 0.0, 0.0);
        let second = history.find(&[walker(-8.5, 0.0)], origin, 1).clone();
        let before = CutBefore {
            transform: Mat4::from_translation(Vec3::new(-9.0, 0.0, 0.0)),
            shown: (None, cell(0.0)),
        };
        assert_eq!(second, [Some(before)]);
        let replaced = history.find(&[walker(-8.0, 0.0)], origin, 2).clone();
        assert_eq!(replaced, [None], "another world's sprite is another");
    }

    /// For 6 frames after a sprite's cell changes, its frame before shows the old cell, so TAA
    /// takes the texels that changed fast. Then it shows its own.
    #[test]
    fn a_new_cell_shows_against_the_old_for_six_frames() {
        let mut history = History::default();
        history.find(&[walker(0.0, 0.0)], DVec3::ZERO, 1);
        history.find(&[walker(0.0, 0.0)], DVec3::ZERO, 1);
        let mut shown = Vec::new();
        for _ in 0..8 {
            let befores = history.find(&[walker(0.0, 1.0)], DVec3::ZERO, 1);
            shown.push(befores[0].expect("drawn before").shown.1);
        }
        let old = [cell(0.0); 6];
        assert_eq!(shown[..6], old);
        assert_eq!(shown[6..], [cell(1.0); 2]);
        // A change within the 6 frames starts them again, against the cell before it.
        let befores = history.find(&[walker(0.0, 2.0)], DVec3::ZERO, 1);
        assert_eq!(befores[0].expect("drawn before").shown.1, cell(1.0));
    }

    /// An ID drawing several cut sprites, as a belt's items, has no frame before, then or next.
    #[test]
    fn an_id_drawing_several_cut_sprites_has_no_frame_before() {
        let mut history = History::default();
        let pair = [walker(0.0, 0.0), walker(1.0, 0.0)];
        let lone = (Mat4::IDENTITY, Sprite::default(), 9);
        history.find(&[pair[0], pair[1], lone], DVec3::ZERO, 1);
        let befores = history
            .find(&[pair[0], lone, pair[1]], DVec3::ZERO, 1)
            .clone();
        assert_eq!(befores[0], None);
        assert_eq!(befores[2], None);
        assert!(befores[1].is_some(), "the lone sprite's");
        let befores = history.find(&[pair[0]], DVec3::ZERO, 1).clone();
        assert_eq!(befores, [None], "drawn twice the frame before");
    }
}
