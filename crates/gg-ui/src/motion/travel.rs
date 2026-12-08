//! Moves what goes from place to place: scrolls, nodes that layout moved, and highlights.

use gg_core::math::Vec2;

use super::run::{Run, Step, aim, go};
use super::{Glide, MotionState, NONE, numbers};
use crate::host::Rect;
use crate::input;
use crate::node::{Dirty, Life, Role, Tree, Widget};
use crate::style::{Moved, Sheet};
use crate::ui::UiState;
use crate::value::Motion;

/// After layout, before rectangles settle: moves scrolls, glides toward nothing and highlights
/// toward their children.
///
/// A node that layout moved, by its `was` and `base`, starts a glide from where it was. A view of
/// another size moves everything at once.
///
/// It gives [`PLACE`](Dirty::PLACE) if any of them moved.
pub(crate) fn travel(ui: &mut UiState, dt: f32) -> Dirty {
    let resized = ui.motions.view != ui.view;
    let laid = ui.dirty.has(Dirty::LAYOUT) || resized;
    ui.motions.view = ui.view;
    input::laid(ui);
    let UiState {
        compiled,
        ambient,
        tree,
        motions,
        ..
    } = ui;
    let (sheet, by, calm) = (&compiled.sheet, Step::new(dt), ambient.reduce_motion);
    let mut moved = motions.scroll(tree, sheet, by, calm || resized);
    if laid {
        motions.start_glides(tree, sheet, resized || calm);
    }
    moved |= !motions.glides.is_empty();
    motions.glide(tree, by);
    moved |= motions.highlight(tree, sheet, by, calm);
    if moved { Dirty::PLACE } else { Dirty::NONE }
}

impl MotionState {
    /// Moves each scroll to where it's sent, and no further than it goes. One that just came is
    /// there. `still` has every scroll be there.
    ///
    /// One at its end whose rows shrank goes back by its motion. So rows that close up, which glide
    /// by the same one, don't jump. True if any moved.
    fn scroll(&mut self, tree: &mut Tree, sheet: &Sheet, by: Step, still: bool) -> bool {
        let mut moved = false;
        for moving in &mut self.scrolls {
            let place = moving.node as usize;
            let node = &mut tree.nodes[place];
            let Widget::Scroll { at, to, most, .. } = &mut node.widget else {
                continue;
            };
            // Layout has passed a hidden one by, and it keeps its place.
            if matches!(node.life, Life::Alive | Life::Entering { .. }) {
                *to = to.max(0.0).min(*most);
            }
            // Input or the data put it there.
            if *at != moving.at {
                moving.run = None;
            }
            if *at != *to || moving.run.is_some() {
                let still = still || self.came[place] || node.life == Life::Gone;
                let motion = match still {
                    true => Motion::None,
                    false => sheet.scroll(node.style, node.states),
                };
                aim(&mut moving.run, [*at], [*to], motion);
                [*at] = go(&mut moving.run, [*to], by);
            }
            moved |= moving.run.is_some() || moving.at != *at;
            moving.at = *at;
        }
        moved
    }

    /// Sends each node that layout moved on its way from where it was seen, if its style says so.
    ///
    /// `still` has every node be where it's put.
    fn start_glides(&mut self, tree: &mut Tree, sheet: &Sheet, still: bool) {
        if still {
            for glide in self.glides.drain(..) {
                tree.glide[glide.node as usize] = Vec2::ZERO;
            }
            return;
        }
        self.carried.clear();
        // Each node's place among the glides.
        self.moved.clear();
        self.moved.resize(tree.nodes.len(), NONE);
        for (place, glide) in self.glides.iter().enumerate() {
            self.moved[glide.node as usize] = place as u32;
        }
        // A highlight's nodes go with it.
        let mut skipped = 0;
        for (at, node) in tree.nodes.iter().enumerate() {
            let above = match node.parent {
                Some(parent) => self.carried[parent as usize],
                None => [Vec2::ZERO; 2],
            };
            let [before, now] = [above[0] + tree.glide[at], above[1]];
            if matches!(node.role, Role::Highlight(_)) {
                skipped = node.end as usize;
            }
            let was = tree.was[at].filter(|_| {
                at >= skipped
                    && !self.came[at]
                    && matches!(node.life, Life::Alive | Life::Entering { .. })
            });
            let motion = match was {
                Some(_) => sheet.transition(node.style, node.states, Moved::Place),
                None => Motion::None,
            };
            let off = match was {
                Some(was) if motion != Motion::None => was.at + before - tree.base[at].at - now,
                _ => Vec2::ZERO,
            };
            self.carried.push([before, now + off]);
            let same = (off - tree.glide[at]).abs().max_element() < 1e-2;
            if same && off != Vec2::ZERO {
                // It goes on as it does. What's under it was worked out for `off`, as good as this.
                continue;
            }
            tree.glide[at] = off;
            let (place, to) = (self.moved[at] as usize, [0.0; 2]);
            match self.glides.get_mut(place) {
                Some(_) if off == Vec2::ZERO => {
                    self.glides.swap_remove(place);
                    if let Some(last) = self.glides.get(place) {
                        self.moved[last.node as usize] = place as u32;
                    }
                }
                Some(Glide { run, .. }) => *run = run.turned(off.into(), to, motion),
                None if off == Vec2::ZERO => {}
                None => self.glides.push(Glide {
                    node: at as u32,
                    run: Run::new(off.into(), to, motion),
                }),
            }
        }
    }

    /// Moves each node on its way to where layout put it.
    fn glide(&mut self, tree: &mut Tree, by: Step) {
        self.glides.retain_mut(|glide| {
            glide.run.step(by);
            let over = glide.run.over();
            let off = if over {
                Vec2::ZERO
            } else {
                glide.run.at().into()
            };
            tree.glide[glide.node as usize] = off;
            !over
        });
    }

    /// Moves each highlight to its child.
    ///
    /// It keeps how far it is from the child, so it stays on a child that layout or a glide moves.
    /// True if any moved.
    fn highlight(&mut self, tree: &mut Tree, sheet: &Sheet, by: Step, calm: bool) -> bool {
        let mut moved = false;
        for (highlight, mark) in tree.highlights.iter_mut().zip(&mut self.marks) {
            let appears = std::mem::take(&mut mark.appears);
            let Some(child) = highlight.child else {
                // What it was at is gone. It fades where it is.
                (mark.child, mark.slide) = (None, None);
                continue;
            };
            // Where the child is seen, in the container's own terms.
            let mut goal = tree.base[child as usize];
            let mut above = Some(child);
            while let Some(i) = above.filter(|&i| i != highlight.of) {
                goal.at += tree.glide[i as usize];
                if let Widget::Scroll { axis, at, .. } = tree.nodes[i as usize].widget {
                    goal.at[axis] -= at;
                }
                above = tree.nodes[i as usize].parent;
            }
            // The component's top node may only place the one that's seen.
            let top = highlight.node as usize;
            let motion = match calm || appears {
                true => Motion::None,
                false => (tree.nodes[top..].iter())
                    .take(tree.nodes[top].end as usize - top)
                    .map(|node| sheet.transition(node.style, node.states, Moved::Place))
                    .find(|motion| *motion != Motion::None)
                    .unwrap_or(Motion::None),
            };
            if motion == Motion::None {
                mark.slide = None;
            } else if mark.child != Some(child) {
                let (is, goal) = (numbers(highlight.rect), numbers(goal));
                let off = std::array::from_fn(|lane| is[lane] - goal[lane]);
                let to = [0.0; 4];
                mark.slide = Some(match &mark.slide {
                    Some(slide) => slide.turned(off, to, motion),
                    None => Run::new(off, to, motion),
                });
            }
            mark.child = Some(child);
            let [x, y, width, height] = go(&mut mark.slide, [0.0; 4], by);
            let rect = Rect {
                at: goal.at + Vec2::new(x, y),
                // A spring that shoots past a small goal would turn it inside out.
                size: (goal.size + Vec2::new(width, height)).max(Vec2::ZERO),
            };
            moved |= std::mem::replace(&mut highlight.rect, rect) != rect;
        }
        moved
    }
}
