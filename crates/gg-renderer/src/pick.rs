//! Picks: what the game's view shows at given pixels.
//!
//! The frames that render the view read picks back from its IDs. Each pick is answered two frames
//! later.

use gg_gpu::MAX_READS;

/// The most picks a frame asks, in [`RenderData::picks`]: as many as a frame reads back.
///
/// [`RenderData::picks`]: crate::RenderData::picks
pub const MAX_PICKS: usize = MAX_READS;

/// A question of what the game's view shows at a pixel.
///
/// A frame reads up to [`MAX_PICKS`] as it renders the view. A capture's pick goes first.
/// Ordinary picks follow in asking order. Later frames read the rest.
///
/// [`Renderer::picked`] answers each pick with the ID of the draw on top there ([`Draws`]), or 0
/// where none drew. The answer comes as the frame two after the reading one begins. A pick outside
/// the view is answered 0 by the frame that would read it.
///
/// [`Renderer::picked`]: crate::Renderer::picked
/// [`Draws`]: crate::Draws
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelPick {
    /// Tells picks apart. It comes back with the answer.
    pub tag: u64,
    /// Column and row in the view's image, from its top left.
    pub pixel: [u32; 2],
}

/// The picks a renderer has been asked, from asked to answered.
///
/// Each step keeps its memory, so frames that pick no more than those before allocate nothing.
#[derive(Default)]
pub(crate) struct Picks {
    /// A capture's pick for this frame only, and whether to read waiting picks too.
    pub(crate) probe: Option<(PixelPick, bool)>,
    /// Asked and not yet read, in order.
    waiting: Vec<PixelPick>,
    /// The pixels the frame being rendered reads.
    pixels: Vec<[u32; 2]>,
    /// Read and not yet answered, in order: the reading frame's number, and the tag.
    pending: Vec<(u64, u64)>,
    /// Answered during the last render: each tag, with the ID read.
    answered: Vec<(u64, u64)>,
}

impl Picks {
    /// Starts a render asked `picks`.
    ///
    /// It forgets the last render's answers and queues `picks` after those already waiting. Picks
    /// wait when a frame didn't begin or read none, or when they were past the [`MAX_READS`] a
    /// frame read. A frame asking at most [`MAX_PICKS`] keeps the waiting ones few.
    ///
    /// # Panics
    ///
    /// - If `picks` are more than [`MAX_PICKS`].
    pub(crate) fn ask(&mut self, picks: &[PixelPick]) {
        assert!(
            picks.len() <= MAX_PICKS,
            "a frame asks at most {MAX_PICKS} picks, as many as it reads; got {}",
            picks.len()
        );
        self.answered.clear();
        self.waiting.extend_from_slice(picks);
    }

    /// Answers the picks frame `frame` read with `ids`, in order, as
    /// [`Frame::ids_read`](gg_gpu::Frame::ids_read) gives them.
    ///
    /// # Panics
    ///
    /// - If `ids` aren't as many as frame `frame` read.
    pub(crate) fn answer(&mut self, (frame, ids): (u64, &[[u32; 2]])) {
        let read = (self.pending.iter())
            .take_while(|&&(by, _)| by == frame)
            .count();
        assert_eq!(
            read,
            ids.len(),
            "frame {frame} read back an ID for each pick it read"
        );
        let answers = (self.pending.drain(..read).zip(ids))
            .map(|((_, tag), &[low, high])| (tag, u64::from(low) | u64::from(high) << 32));
        self.answered.extend(answers);
    }

    /// Whether any pick waits for a frame to read it.
    pub(crate) fn wait(&self) -> bool {
        self.probe.is_some() || !self.waiting.is_empty()
    }

    /// Takes the waiting picks that frame `frame` reads, and returns their pixels in reading order.
    ///
    /// The frame reads them from the view's IDs, `size` pixels, as [`PixelPick`] describes.
    /// Picks outside the view answer 0. If the frame renders no view, all answer 0.
    pub(crate) fn take(&mut self, frame: u64, size: Option<[u32; 2]>) -> &[[u32; 2]] {
        self.pixels.clear();
        if let Some((pick, read_waiting)) = self.probe.take() {
            self.take_one(pick, frame, size);
            if !read_waiting {
                return &self.pixels;
            }
        }
        let mut kept = 0;
        for i in 0..self.waiting.len() {
            let pick = self.waiting[i];
            if !self.take_one(pick, frame, size) {
                self.waiting[kept] = pick;
                kept += 1;
            }
        }
        self.waiting.truncate(kept);
        &self.pixels
    }

    /// False only if `pick` must wait for room in a later frame.
    fn take_one(&mut self, pick: PixelPick, frame: u64, size: Option<[u32; 2]>) -> bool {
        let [x, y] = pick.pixel;
        if !size.is_some_and(|[width, height]| x < width && y < height) {
            self.answered.push((pick.tag, 0));
        } else if self.pixels.len() < MAX_READS {
            self.pixels.push(pick.pixel);
            self.pending.push((frame, pick.tag));
        } else {
            return false;
        }
        true
    }

    /// Answered during the last render: each tag, with the ID read.
    pub(crate) fn answered(&self) -> &[(u64, u64)] {
        &self.answered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_capture_picks_only_its_pixel_even_when_ordinary_picks_wait() {
        let mut picks = Picks::default();
        let size = Some([4, 3]);
        picks.ask(&[PixelPick {
            tag: 1,
            pixel: [0, 1],
        }]);
        picks.probe = Some((
            PixelPick {
                tag: 2,
                pixel: [2, 0],
            },
            false,
        ));
        assert_eq!(picks.take(1, size), [[2, 0]]);
        assert_eq!(picks.take(2, size), [[0, 1]]);
        picks.answer((1, &[[5, 0]]));
        picks.answer((2, &[[9, 0]]));
        assert_eq!(picks.answered(), [(2, 5), (1, 9)]);
    }

    /// Picks across frames, each frame answering what the one two before read.
    ///
    /// - A pick outside the view is answered 0 at once.
    /// - Some IDs have their high halves set.
    /// - A frame reads none, and is answered with none two later.
    /// - More picks than a frame reads: the next frame reads the rest.
    /// - Picks while a frame doesn't begin wait for one that does.
    /// - A frame without the view answers 0 to every pick waiting.
    #[test]
    fn each_pick_is_answered_by_the_ids_its_frame_read() {
        let pick = |tag, pixel| PixelPick { tag, pixel };
        let mut picks = Picks::default();
        let in_view = Some([4, 3]);
        picks.ask(&[
            pick(1, [0, 0]),
            pick(2, [4, 0]),
            pick(3, [3, 2]),
            pick(4, [1, 3]),
        ]);
        picks.answer((0, &[]));
        assert_eq!(picks.take(1, in_view), [[0, 0], [3, 2]]);
        assert_eq!(picks.answered(), [(2, 0), (4, 0)]);

        // Frame 2 reads none.
        picks.ask(&[]);
        picks.answer((0, &[]));
        assert!(picks.take(2, in_view).is_empty());
        assert!(picks.answered().is_empty(), "the last render's");

        // Frame 3 doesn't begin at first, so what it was asked waits with what it's asked next.
        // That is more than a frame reads, so the next frame reads the rest.
        let many: Vec<PixelPick> = (0..MAX_PICKS as u64 + 2)
            .map(|tag| pick(100 + tag, [tag as u32 % 4, 1]))
            .collect();
        let (first, rest) = many.split_at(MAX_PICKS);
        picks.ask(first);
        picks.ask(rest);
        picks.answer((1, &[[7, 0], [8, 1]]));
        assert_eq!(picks.answered(), [(1, 7), (3, 8 | 1 << 32)]);
        assert_eq!(picks.take(3, in_view).len(), MAX_READS);

        // Frame 4 doesn't begin at first, so its picks wait.
        picks.ask(&[pick(200, [2, 2])]);
        picks.ask(&[pick(201, [3, 0])]);
        picks.answer((2, &[]));
        let read = picks.take(4, in_view);
        assert_eq!(read, [[0, 1], [1, 1], [2, 2], [3, 0]]);
        assert!(picks.answered().is_empty());

        // Frame 5 shows no view.
        picks.ask(&[pick(300, [0, 0])]);
        let ids: Vec<[u32; 2]> = (0..MAX_READS as u32).map(|i| [i, 0]).collect();
        picks.answer((3, &ids));
        assert!(picks.take(5, None).is_empty());
        let answered = picks.answered();
        assert_eq!(answered.len(), MAX_READS + 1);
        assert_eq!(answered[MAX_READS - 1], (100 + MAX_READS as u64 - 1, 63));
        assert_eq!(answered[MAX_READS], (300, 0));

        picks.ask(&[]);
        picks.answer((4, &[[1, 0], [2, 0], [3, 0], [4, 0]]));
        let tags: Vec<(u64, u64)> = picks.answered().to_vec();
        let last = 100 + MAX_READS as u64;
        assert_eq!(tags, [(last, 1), (last + 1, 2), (200, 3), (201, 4)]);
    }

    #[test]
    #[should_panic(expected = "a frame asks at most 64 picks")]
    fn a_frame_asking_more_than_it_reads_is_a_bug() {
        let pick = PixelPick {
            tag: 0,
            pixel: [0, 0],
        };
        Picks::default().ask(&[pick; MAX_PICKS + 1]);
    }

    #[test]
    #[should_panic(expected = "read back an ID for each pick it read")]
    fn ids_for_other_picks_are_a_bug() {
        let mut picks = Picks::default();
        picks.ask(&[PixelPick {
            tag: 1,
            pixel: [0, 0],
        }]);
        picks.take(1, Some([1, 1]));
        picks.answer((1, &[]));
    }
}
