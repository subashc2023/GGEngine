//! Writes what a tree draws, as pieces in order.
//!
//! A node draws its shadow, its fill with its border, then its image or its text. Its children
//! follow it in the tree, so they draw over it.

use gg_core::math::{Vec2, Vec4};

use crate::host::{ImageId, Most, Paint, Piece, Rect, TextLook};
use crate::layout::{
    broken_text, landing, length, lengths, on_pixels, pixels, scrolled, settle_selection_span,
    soft_breaks,
};
use crate::node::{Fit, Kind, Leaving, Life, Look, Part, Picture, Role, Tree, Widget};
use crate::ui::UiState;
use crate::widgets;

/// Step 7: appends the pieces of `ui`'s shown nodes, in the file's order.
///
/// - Each subtree that's leaving draws before the node it was before
///   ([`Leaving::before`](crate::node::Leaving)), from [`UiState::leaving`].
/// - What's wholly outside its clip, or the view, isn't there. Neither is what has no alpha.
/// - The pieces leave no clip behind them.
/// - [`Paint::most`] gains what `ui` paints at most, and `into` keeps room for it all. So painting
///   the same UIs again allocates nothing, wherever they've scrolled.
pub(crate) fn paint(ui: &UiState, into: &mut Paint) {
    let Some(view) = ui.tree.laid.view() else {
        return;
    };
    let draws = |most: &Most| most.panels + most.images + most.texts;
    let before = draws(&into.most);
    let mut painter = Painter {
        into,
        view: Rect {
            at: Vec2::ZERO,
            size: view,
        },
        pixel: pixels(ui.pixel),
        clip: None,
        paper_white: ui.ambient.paper_white,
    };
    let count = ui.tree.nodes.len();
    let mut departures = Departures::new(&ui.departures, count);
    for i in 0..=count {
        for gone in departures.before(i) {
            let inside = gone.first as usize..(gone.end as usize).min(ui.leaving.nodes.len());
            for i in inside {
                let draws = ui.leaving.nodes[i].life != Life::Gone;
                if draws && ui.leaving.laid.has_settled(i) {
                    painter.node(&ui.leaving, i, gone.opacity);
                }
            }
        }
        let Some(node) = ui.tree.nodes.get(i) else {
            break;
        };
        let draws = match node.life {
            Life::Entering { .. } | Life::Alive => node.shows,
            Life::Leaving { .. } => true,
            Life::Gone => false,
        };
        if draws && ui.tree.laid.has_settled(i) {
            painter.node(&ui.tree, i, 1.0);
        }
    }
    painter.clip_to(None);
    let drew = draws(&into.most) - before;
    into.most.pieces += 2 * drew + usize::from(drew > 0);
    // Twice the room when it's short, so a count that changes a little doesn't grow it again.
    let most = into.most;
    if into.pieces.capacity() < most.pieces {
        (into.pieces).reserve((2 * most.pieces).saturating_sub(into.pieces.len()));
    }
    if into.text.capacity() < most.text {
        (into.text).reserve((2 * most.text).saturating_sub(into.text.len()));
    }
    let most_soft = into.most_soft;
    if into.soft_breaks.capacity() < most_soft {
        (into.soft_breaks).reserve((2 * most_soft).saturating_sub(into.soft_breaks.len()));
    }
}

/// The subtrees that are leaving, by the node each draws before.
struct Departures<'a> {
    all: &'a [Leaving],
    /// The tree's length, which what draws last is before.
    last: usize,
    /// Those not drawn yet, if they're in order: a rebuild adds them so. Otherwise each place looks
    /// through them all.
    rest: Option<&'a [Leaving]>,
    /// The next place that one is before.
    next: Option<usize>,
}

impl<'a> Departures<'a> {
    fn new(all: &'a [Leaving], last: usize) -> Self {
        let place = |gone: &Leaving| (gone.before as usize).min(last);
        Self {
            all,
            last,
            rest: all.is_sorted_by_key(place).then_some(all),
            next: all.iter().map(place).min(),
        }
    }

    /// Those that draw before node `i`. Ask for each node once, in order.
    fn before(&mut self, i: usize) -> impl Iterator<Item = &'a Leaving> + use<'a> {
        let last = self.last;
        let place = move |gone: &Leaving| (gone.before as usize).min(last);
        let here: &[Leaving] = match (&mut self.rest, self.next == Some(i)) {
            (_, false) => &[],
            (Some(rest), true) => {
                let (here, after) = rest.split_at(rest.partition_point(|gone| place(gone) <= i));
                *rest = after;
                self.next = after.first().map(place);
                here
            }
            (None, true) => {
                self.next = self.all.iter().map(place).filter(|&at| at > i).min();
                self.all
            }
        };
        (here.iter()).filter(move |gone| place(gone) == i && !gone.done)
    }
}

/// Writes pieces, with the clip that the last of them are in.
struct Painter<'a> {
    into: &'a mut Paint,
    view: Rect,
    pixel: f32,
    clip: Option<Rect>,
    /// [`Ambient::paper_white`](crate::Ambient::paper_white).
    paper_white: f32,
}

/// `look` with its own colors as bright as its `light` says, where white shows at `paper_white`
/// nits: its fill, border, tint and text. `None` if they stay as they are.
///
/// White is then `light / paper_white`, past 1 for light past the paper white. Shadows, glows and
/// outlines stay, because they're the dark and the soft round it.
fn lit(look: &Look, paper_white: f32) -> Option<Look> {
    let lights = look.light > 0.0 && paper_white > 0.0;
    let by = look.light / paper_white;
    if !lights || !by.is_finite() {
        return None;
    }
    let brighter = |color: Vec4| (color.truncate() * by).extend(color.w);
    Some(Look {
        fill: look.fill.map(brighter),
        border_color: brighter(look.border_color),
        tint: brighter(look.tint),
        text_color: brighter(look.text_color),
        ..*look
    })
}

/// A node as it's drawn: what each of its pieces needs.
#[derive(Clone, Copy)]
struct Drawn<'a> {
    tree: &'a Tree,
    i: usize,
    look: &'a Look,
    rect: Rect,
    scale: f32,
    /// Its rectangle and its scale once nothing moves.
    rest: (Rect, f32),
    opacity: f32,
    clip: Option<Rect>,
    still: bool,
}

impl Drawn<'_> {
    /// `units` of the node's, as large as they draw.
    fn scaled(&self, units: f32) -> f32 {
        length(units) * self.scale
    }

    /// `units` of the node's as large as they draw, a whole number of pixels once it rests, with
    /// `pixel` to a unit.
    fn whole(&self, units: f32, pixel: f32) -> f32 {
        let rest = length(units) * self.rest.1 * pixel;
        self.scaled(units) + (rest.round() - rest) / pixel
    }

    fn fades(&self, rect: Rect) -> [f32; 4] {
        fades(self.tree, self.i, rect)
    }
}

/// How much of `rect`, node `i`'s, shows at each corner, as the edges of its scrolls fade it: top
/// left, top right, bottom left, bottom right.
///
/// - An edge fades as far as there's something past it, so a list at its top isn't faded there.
/// - Colors go from corner to corner, so the alpha of one that's outside would dim a tall piece all
///   the way. What's longer than twice the fade is dimmed less, the longer the less.
fn fades(tree: &Tree, i: usize, rect: Rect) -> [f32; 4] {
    let mut alphas = [1.0; 4];
    let mut next = tree.laid.fades(i);
    while let Some(scroll) = next {
        let parent = tree.laid.fades(scroll);
        debug_assert!(
            parent.is_none_or(|p| p < scroll),
            "fading scroll chain must ascend in pre-order: {parent:?} >= {scroll}"
        );
        next = parent;
        let Widget::Scroll { axis, fade, .. } = tree.nodes[scroll].widget else {
            break;
        };
        let axis = axis.min(1);
        let [at, most] = scrolled(&tree.nodes[scroll]).unwrap_or_default();
        // How much of each edge's fade there is.
        let past = [at, most - at].map(|past| (past / length(fade)).clamp(0.0, 1.0));
        let scale = tree.scales[scroll];
        let padding = lengths(&tree.boxes[scroll].padding).map(|units| units * scale);
        let room = tree.rects[scroll].inside(padding);
        let fade = (length(fade) * scale).max(1e-6);
        let least = (1.0 - 2.0 * fade / rect.size[axis].max(1e-6)).max(0.0);
        let alpha = |point: f32| {
            let into = [point - room.at[axis], room.end()[axis] - point];
            let lost = |side: usize| past[side] * (1.0 - (into[side] / fade).clamp(0.0, 1.0));
            ((1.0 - lost(0)) * (1.0 - lost(1))).max(least)
        };
        let ends = [alpha(rect.at[axis]), alpha(rect.end()[axis])];
        for (corner, shown) in alphas.iter_mut().enumerate() {
            *shown *= ends[[corner % 2, corner / 2][axis]];
        }
    }
    alphas
}

/// What `node`'s opacity is multiplied by: the opacities above it, and its scrolls' fades as one
/// alpha. It's 1 for a tree that hasn't settled.
///
/// The leaving tree has none of what's above, so a subtree that goes there takes this as its
/// [`Leaving::opacity`].
pub(crate) fn opacity_above(tree: &Tree, node: usize) -> f32 {
    let Some(above) = tree.nodes[node].parent else {
        return 1.0;
    };
    match tree.laid.has_settled(node) {
        true => tree.opacities[above as usize] * mean(fades(tree, node, tree.rects[node])),
        false => 1.0,
    }
}

/// `color` with its alpha times `by`.
fn faded(color: Vec4, by: f32) -> Vec4 {
    color.with_w(color.w * by)
}

fn mean(alphas: [f32; 4]) -> f32 {
    alphas.iter().sum::<f32>() / 4.0
}

/// `rect` larger by `units` on each side.
fn grown(rect: Rect, units: f32) -> Rect {
    Rect {
        at: rect.at - units,
        size: rect.size + units * 2.0,
    }
}

/// What node `drawn`'s image in `rect` shows in: its clip, less what its `reveal` hides.
fn revealed(drawn: &Drawn<'_>, rect: Rect) -> Option<Rect> {
    let reveal = drawn.look.reveal;
    if reveal >= 1.0 {
        return drawn.clip;
    }
    let shown = Rect {
        at: rect.at,
        size: rect.size * Vec2::new(reveal.max(0.0), 1.0),
    };
    Some(drawn.clip.map_or(shown, |clip| shown.within(clip)))
}

fn has_room(rect: Rect) -> bool {
    rect.size.cmpgt(Vec2::ZERO).all()
}

// What a look draws wherever its node is, which painting and counting ask alike.

fn shadowless(look: &Look) -> bool {
    look.shadow_color.w <= 0.0 || look.reveal <= 0.0
}

fn shines(look: &Look) -> bool {
    look.shine.y > 0.0 && look.shine_color != Vec4::ZERO
}

fn bordered(look: &Look) -> bool {
    look.border > 0.0 && look.border_color.w > 0.0
}

/// Whether `look` has a fill, a border or a shine, and reveals it. `masked` leaves the shine and
/// the reveal to its image.
fn has_panel(look: &Look, masked: bool) -> bool {
    let reveal = if masked { 1.0 } else { look.reveal };
    let filled = look.fill.iter().any(|color| color.w > 0.0);
    (filled || bordered(look) || !masked && shines(look)) && reveal > 0.0
}

fn glows(look: &Look) -> bool {
    look.glow > 0.0 && look.glow_color.w > 0.0
}

/// Whether a text of `color` draws: its letters, its shadow or its outline.
fn writes(color: Vec4, effects: &TextLook) -> bool {
    color.w > 0.0
        || effects.shadow_color.w > 0.0
        || effects.outline > 0.0 && effects.outline_color.w > 0.0
}

/// How many times a text with `effects` draws its glyphs: its own, a shadow's and an outline's.
fn coats(effects: &TextLook) -> usize {
    let outlined = effects.outline > 0.0 && effects.outline_color.w > 0.0;
    1 + usize::from(effects.shadow_color.w > 0.0) + usize::from(outlined)
}

/// Adds to `most` what node `drawn` paints at most: by its look, wherever its scrolls are and
/// however their edges fade it.
fn count(drawn: &Drawn<'_>, most: &mut Most, most_soft: &mut usize) {
    let (tree, i, look) = (drawn.tree, drawn.i, drawn.look);
    let node = &tree.nodes[i];
    let masked = matches!(node.widget, Widget::Image { mask: true, .. });
    let selection_spans = matches!(node.role, Role::Part(Part::Selection, _))
        .then(|| tree.laid.selection_spans(i))
        .filter(|spans| !spans.is_empty());
    if let Some(spans) = selection_spans {
        let spans = spans.len();
        most.panels +=
            spans * (usize::from(!shadowless(look)) + usize::from(has_panel(look, masked)));
        if tree.boxes[i].picture.is_some() {
            // Nine cuts at most per selection span.
            most.images += spans * 9;
        }
    } else if has_room(drawn.rect) {
        most.panels += usize::from(!shadowless(look)) + usize::from(has_panel(look, masked));
        if tree.boxes[i].picture.is_some() {
            // Nine cuts at most.
            most.images += 9;
        }
    }
    match node.widget {
        Widget::Image {
            image: Some(_),
            mask: true,
            ..
        } => most.panels += 1,
        Widget::Image { image: Some(_), .. } => most.images += 1,
        _ if node.kind == Kind::Text => {
            most.panels += usize::from(glows(look));
            let bytes = broken_text(tree, i).len();
            if bytes > 0 && writes(look.text_color, &look.text) {
                let glyphs = bytes * coats(&look.text);
                most.texts += 1;
                most.text += bytes;
                most.glyphs += glyphs;
                most.longest = most.longest.max(glyphs);
                *most_soft += soft_breaks(tree, i).len();
            }
        }
        _ => {}
    }
}

impl Painter<'_> {
    fn clip_to(&mut self, clip: Option<Rect>) {
        if self.clip != clip {
            self.clip = clip;
            self.into.pieces.push(Piece::Clip(clip));
        }
    }

    /// Whether some of `rect` is in `clip` and the view.
    fn sees(&self, rect: Rect, clip: Option<Rect>) -> bool {
        let within = clip.map_or(self.view, |clip| clip.within(self.view));
        has_room(rect.within(within))
    }

    /// Adds `piece`, which covers `rect`, if it's [seen](Self::sees).
    fn add(&mut self, piece: Piece, rect: Rect, clip: Option<Rect>) {
        if self.sees(rect, clip) {
            self.clip_to(clip);
            self.into.pieces.push(piece);
        }
    }

    /// Whether what was painted since `start`, as `(pieces, text, most)`, is within what was
    /// counted since.
    fn drew_within(&self, (pieces, text, counted): (usize, usize, Most)) -> bool {
        let mut drew = Most::default();
        for piece in &self.into.pieces[pieces..] {
            match piece {
                Piece::Clip(_) => {}
                Piece::Panel { .. } => drew.panels += 1,
                Piece::Image { .. } => drew.images += 1,
                Piece::Text { .. } => drew.texts += 1,
            }
        }
        let most = &self.into.most;
        drew.panels <= most.panels - counted.panels
            && drew.images <= most.images - counted.images
            && drew.texts <= most.texts - counted.texts
            && self.into.text.len() - text <= most.text - counted.text
    }

    /// Draws node `i` of `tree`, at `opacity` times its own, and counts what it draws at most.
    fn node(&mut self, tree: &Tree, i: usize, opacity: f32) {
        let opacity = tree.opacities[i] * opacity;
        if opacity.is_nan() || opacity <= 0.0 || widgets::hides(tree, i) {
            return;
        }
        let lit = lit(&tree.shown[i], self.paper_white);
        let drawn = Drawn {
            tree,
            i,
            look: lit.as_ref().unwrap_or(&tree.shown[i]),
            rect: tree.rects[i],
            scale: tree.scales[i],
            rest: tree.laid.rest(i),
            opacity,
            clip: tree.clips[i],
            still: tree.laid.still(i),
        };
        let start = (self.into.pieces.len(), self.into.text.len(), self.into.most);
        count(&drawn, &mut self.into.most, &mut self.into.most_soft);
        let node = &tree.nodes[i];
        let masked = matches!(node.widget, Widget::Image { mask: true, .. });
        let selection_spans = matches!(node.role, Role::Part(Part::Selection, _))
            .then(|| tree.laid.selection_spans(i))
            .filter(|spans| !spans.is_empty());
        if let Some(spans) = selection_spans {
            for &span in spans {
                let rect = settle_selection_span(tree, i, span, self.pixel);
                if has_room(rect) {
                    let span_drawn = Drawn { rect, ..drawn };
                    self.shadow(&span_drawn);
                    if let Some(picture) = tree.boxes[i].picture {
                        self.nine(&span_drawn, picture);
                    }
                    self.panel(&span_drawn, masked);
                }
            }
        } else if has_room(drawn.rect) {
            self.shadow(&drawn);
            if let Some(picture) = tree.boxes[i].picture {
                self.nine(&drawn, picture);
            }
            self.panel(&drawn, masked);
        }
        match node.widget {
            Widget::Image {
                image: Some(image),
                natural,
                fit,
                mask,
            } => self.image(&drawn, image, natural, fit, mask),
            _ if node.kind == Kind::Text => self.text(&drawn),
            _ => {}
        }
        debug_assert!(
            self.drew_within(start),
            "node {i} painted past its count: {:?}",
            &self.into.pieces[start.0..]
        );
    }

    /// The node's shadow: a panel under it, larger by the blur and soft by as much.
    fn shadow(&mut self, drawn: &Drawn<'_>) {
        let look = drawn.look;
        if shadowless(look) {
            return;
        }
        let blur = drawn.scaled(look.shadow.z);
        let mut rect = grown(drawn.rect, blur);
        rect.at += look.shadow.truncate() * drawn.scale;
        if !rect.at.is_finite() || !self.sees(rect, drawn.clip) {
            return;
        }
        let color = faded(look.shadow_color, drawn.opacity);
        let panel = Piece::Panel {
            rect,
            // It fades with its node, not by where it reaches.
            colors: drawn.fades(drawn.rect).map(|fade| faded(color, fade)),
            radius: self.radius(drawn) + blur,
            softness: blur,
            border: 0.0,
            border_color: Vec4::ZERO,
            shine: Vec2::ZERO,
            shine_color: Vec4::ZERO,
            reveal: look.reveal,
            mask: None,
        };
        self.add(panel, rect, drawn.clip);
    }

    /// How round the node's corners draw: at most half of its smaller side.
    fn radius(&self, drawn: &Drawn<'_>) -> f32 {
        let most = drawn.rect.size.min_element() / 2.0;
        drawn.scaled(drawn.look.radius).min(most)
    }

    /// The node's fill, border and shine. `masked` leaves the shine and the reveal to its image.
    fn panel(&mut self, drawn: &Drawn<'_>, masked: bool) {
        let look = drawn.look;
        // Most of a long list is outside its clip, so that's asked before how it fades.
        if !has_panel(look, masked) || !self.sees(drawn.rect, drawn.clip) {
            return;
        }
        let reveal = if masked { 1.0 } else { look.reveal };
        let shines = !masked && shines(look);
        let bordered = bordered(look);
        let fades = drawn.fades(drawn.rect);
        let fade = mean(fades) * drawn.opacity;
        if fade <= 0.0 {
            return;
        }
        let panel = Piece::Panel {
            rect: drawn.rect,
            colors: std::array::from_fn(|corner| {
                faded(look.fill[corner], fades[corner] * drawn.opacity)
            }),
            radius: self.radius(drawn),
            softness: drawn.scaled(look.softness),
            border: if bordered { self.border(drawn) } else { 0.0 },
            border_color: faded(look.border_color, fade),
            shine: if shines { look.shine } else { Vec2::ZERO },
            // Its light is added whatever the alpha, so it all fades.
            shine_color: if shines {
                look.shine_color * fade
            } else {
                Vec4::ZERO
            },
            reveal,
            mask: None,
        };
        self.add(panel, drawn.rect, drawn.clip);
    }

    /// How thick the node's border draws: a pixel at least, and whole pixels once it's still.
    fn border(&self, drawn: &Drawn<'_>) -> f32 {
        (drawn.whole(drawn.look.border, self.pixel)).max(1.0 / self.pixel)
    }

    /// The node's picture as its fill, cut into nine: its corners keep their size, its edges
    /// stretch one way and its middle both.
    fn nine(&mut self, drawn: &Drawn<'_>, picture: Picture) {
        let rect = drawn.rect;
        let fade = mean(drawn.fades(rect)) * drawn.opacity;
        let tint = faded(drawn.look.tint, fade);
        let clip = revealed(drawn, rect);
        if picture.slice <= 0.0 || picture.slice.is_nan() {
            self.cut_out(picture.image, rect, tint, [Vec2::ZERO, Vec2::ONE], clip);
            return;
        }
        let slice = picture.slice.min(0.5);
        let width = drawn.whole(picture.width, self.pixel).max(0.0);
        let width = width.min(rect.size.min_element() / 2.0);
        let (start, end) = (rect.at, rect.end());
        let across = [start.x, start.x + width, end.x - width, end.x];
        let down = [start.y, start.y + width, end.y - width, end.y];
        let cuts = [0.0, slice, 1.0 - slice, 1.0];
        for row in 0..3 {
            for column in 0..3 {
                let at = Vec2::new(across[column], down[row]);
                let size = Vec2::new(across[column + 1], down[row + 1]) - at;
                let uv = [
                    Vec2::new(cuts[column], cuts[row]),
                    Vec2::new(cuts[column + 1], cuts[row + 1]),
                ];
                self.cut_out(picture.image, Rect { at, size }, tint, uv, clip);
            }
        }
    }

    /// The part of `image` that `uv` gives, over `rect`.
    fn cut_out(
        &mut self,
        image: ImageId,
        rect: Rect,
        tint: Vec4,
        uv: [Vec2; 2],
        clip: Option<Rect>,
    ) {
        if tint.w > 0.0 {
            let piece = Piece::Image {
                rect,
                image,
                tint,
                uv,
            };
            self.add(piece, rect, clip);
        }
    }

    /// An image node's texture, in its box less its padding.
    fn image(&mut self, drawn: &Drawn<'_>, image: ImageId, natural: Vec2, fit: Fit, mask: bool) {
        let look = drawn.look;
        let padding = lengths(&drawn.tree.boxes[drawn.i].padding);
        let inside = |rect: Rect, scale| rect.inside(padding.map(|units| units * scale));
        let room = inside(drawn.rect, drawn.scale);
        if !has_room(room) || look.reveal <= 0.0 {
            return;
        }
        let shaped = natural.is_finite() && natural.cmpgt(Vec2::ZERO).all();
        // How much larger than its texture it'd be to fill the room each way.
        let larger = |room: Rect| match shaped {
            true => room.size / natural,
            false => Vec2::ONE,
        };
        let round = |side: fn(Vec2) -> f32| {
            let shaped = |room: Rect| {
                let size = natural * side(larger(room));
                Rect {
                    at: room.middle() - size / 2.0,
                    size,
                }
            };
            let rect = shaped(room);
            if drawn.still {
                return on_pixels(rect, self.pixel);
            }
            let rest = shaped(inside(drawn.rest.0, drawn.rest.1));
            landing(rect, rest, on_pixels(rest, self.pixel))
        };
        let (rect, shown) = match fit {
            Fit::Contain if shaped => (round(Vec2::min_element), Vec2::ONE),
            // A mask has no part of a texture to give, so its clip cuts it.
            Fit::Cover if shaped && mask => (round(Vec2::max_element), Vec2::ONE),
            Fit::Cover if shaped => {
                let larger = larger(room);
                (room, larger / larger.max_element())
            }
            _ => (room, Vec2::ONE),
        };
        let fades = drawn.fades(drawn.rect);
        let fade = mean(fades) * drawn.opacity;
        let tint = faded(look.tint, fade);
        if !mask {
            let uv = [0.5 - shown / 2.0, 0.5 + shown / 2.0];
            self.cut_out(image, rect, tint, uv, revealed(drawn, rect));
            return;
        }
        let shines = shines(look);
        if tint.w <= 0.0 && !shines {
            return;
        }
        let panel = Piece::Panel {
            rect,
            colors: fades.map(|fade| faded(look.tint, fade * drawn.opacity)),
            radius: 0.0,
            softness: 0.0,
            border: 0.0,
            border_color: Vec4::ZERO,
            shine: look.shine,
            shine_color: look.shine_color * fade,
            reveal: look.reveal,
            mask: Some(image),
        };
        let clip = match fit {
            Fit::Cover => Some(drawn.clip.map_or(room, |clip| room.within(clip))),
            _ => drawn.clip,
        };
        self.add(panel, rect, clip);
    }

    /// The node's text, over its glow.
    fn text(&mut self, drawn: &Drawn<'_>) {
        let (tree, look) = (drawn.tree, drawn.look);
        let text = broken_text(tree, drawn.i);
        let shown = match tree.nodes[drawn.i].widget {
            Widget::Text {
                reveal: Some(characters),
                ..
            } => {
                let next = text.char_indices().nth(characters as usize);
                next.map_or(text.len(), |(at, _)| at)
            }
            _ => text.len(),
        };
        if shown == 0 {
            return;
        }
        let boxed = &tree.boxes[drawn.i];
        let align = [boxed.text_align, boxed.align[1]];
        let mut shares = Vec2::new(align[0].share(), align[1].share());
        // A text that runs right to left starts on the right, and the host aligns it so.
        if tree.measured[drawn.i].rtl {
            shares.x = 1.0 - shares.x;
        }
        let placed = |rect: Rect, scale: f32| {
            let room = rect.inside(lengths(&boxed.padding).map(|units| units * scale));
            room.at + room.size * shares
        };
        let at = placed(drawn.rect, drawn.scale);
        let size = tree.measured[drawn.i].is * drawn.scale;
        let rect = Rect {
            at: at - size * shares,
            size,
        };
        let effects = TextLook {
            outline_color: faded(look.text.outline_color, drawn.opacity),
            shadow_color: faded(look.text.shadow_color, drawn.opacity),
            ..look.text
        };
        let em = length(look.text_size) * drawn.scale;
        // Letters, outlines and shadows reach out of the box that a text is measured as.
        let shadow = match effects.shadow_color.w > 0.0 {
            true => effects.shadow.abs().max_element() + effects.shadow_softness,
            false => 0.0,
        };
        let reach = grown(rect, em * (0.25 + effects.outline.max(shadow)));
        let glows = glows(look);
        let seen = self.sees(reach, drawn.clip);
        if !seen && !glows {
            return;
        }
        let [a, b, c, d] = drawn.fades(rect);
        let fade = [(a + b) / 2.0, (c + d) / 2.0];
        if fade == [0.0; 2] {
            return;
        }
        if glows {
            self.glow(drawn, rect, fade);
        }
        if !seen || !writes(look.text_color, &effects) || em <= 0.0 {
            return;
        }
        let start = self.into.text.len() as u32;
        self.into.text.push_str(text);
        let soft = soft_breaks(tree, drawn.i);
        let soft_start = self.into.soft_breaks.len() as u32;
        self.into.soft_breaks.extend_from_slice(soft);
        let soft_range = soft_start..self.into.soft_breaks.len() as u32;
        let (rect, scale) = drawn.rest;
        let rest = length(tree.target[drawn.i].text_size) * scale;
        let piece = Piece::Text {
            at,
            rest: (placed(rect, scale), rest),
            text: start..self.into.text.len() as u32,
            soft_breaks: soft_range,
            font: boxed.font,
            size: em,
            align,
            color: faded(look.text_color, drawn.opacity),
            effects,
            fade,
            shown: (shown < text.len()).then_some(shown as u32),
        };
        self.add(piece, reach, drawn.clip);
    }

    /// A text's wide glow: a panel as round as it's tall, strongest along the text's middle.
    fn glow(&mut self, drawn: &Drawn<'_>, rect: Rect, fade: [f32; 2]) {
        let look = drawn.look;
        let blur = drawn.scaled(look.glow);
        let rect = grown(rect, blur);
        let soft = rect.size.min_element() / 2.0;
        let color = faded(look.glow_color, drawn.opacity);
        let panel = Piece::Panel {
            rect,
            colors: [fade[0], fade[0], fade[1], fade[1]].map(|fade| faded(color, fade)),
            radius: soft,
            softness: soft,
            border: 0.0,
            border_color: Vec4::ZERO,
            shine: Vec2::ZERO,
            shine_color: Vec4::ZERO,
            reveal: 1.0,
            mask: None,
        };
        self.add(panel, rect, drawn.clip);
    }
}

#[cfg(test)]
mod tests;
