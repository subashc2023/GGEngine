//! What's painted, on trees grown from files, laid out and settled.

use gg_core::math::{Vec3, srgb_to_linear};

use super::*;
use crate::allocations::counted;
use crate::host::{Align, FontId};
use crate::layout::{lay_out, settle};
use crate::node::{Role, Tree};
use crate::testing::{Host, grow};

/// The UI of `text`, laid out in a view of 1,920 by 1,080, at a pixel a unit.
fn laid(text: &str) -> UiState {
    let mut ui = grow(text);
    lay_out(
        &mut ui.tree,
        &mut Host::default(),
        Vec2::new(1920.0, 1080.0),
    );
    settle(&mut ui.tree, 1.0);
    ui
}

fn painted(ui: &UiState) -> Paint {
    let mut into = Paint::default();
    paint(ui, &mut into);
    into
}

/// Settles `ui`, then what it paints.
fn again(ui: &mut UiState) -> Paint {
    settle(&mut ui.tree, ui.pixel);
    settle(&mut ui.leaving, ui.pixel);
    painted(ui)
}

fn named(ui: &UiState, name: &str) -> usize {
    ui.find(name).expect("a node") as usize
}

fn area(x: f32, y: f32, wide: f32, tall: f32) -> Rect {
    Rect {
        at: Vec2::new(x, y),
        size: Vec2::new(wide, tall),
    }
}

/// The red of each panel's first corner, in order: what tests tell panels apart by. Reds are in
/// sRGB, so `#0a0000` is ten.
fn reds(paint: &Paint) -> Vec<i32> {
    let red = |piece: &Piece| match piece {
        Piece::Panel { colors, .. } => {
            let sought = colors[0].x;
            (0..=255).min_by(|a, b| {
                let off = |red: &i32| (srgb_to_linear(*red as f32 / 255.0) - sought).abs();
                off(a).total_cmp(&off(b))
            })
        }
        _ => None,
    };
    paint.pieces.iter().filter_map(red).collect()
}

/// The panels' rectangles and their corners' alphas.
fn panels(paint: &Paint) -> Vec<(Rect, [f32; 4])> {
    let panel = |piece: &Piece| match piece {
        Piece::Panel { rect, colors, .. } => Some((*rect, colors.map(|color| color.w))),
        _ => None,
    };
    paint.pieces.iter().filter_map(panel).collect()
}

fn assert_near(is: [f32; 4], want: [f32; 4], what: &str) {
    let near = is
        .iter()
        .zip(want)
        .all(|(is, want)| (is - want).abs() < 1e-4);
    assert!(near, "{what}: {is:?}, not {want:?}");
}

/// Copies the subtree of `node` to the leaving tree, as a rebuild does, to draw before `before`.
fn leave(ui: &mut UiState, node: usize, before: u32) {
    let (from, to) = (&ui.tree, &mut ui.leaving);
    let first = to.nodes.len() as u32;
    let moved = |index: u32| index - node as u32 + first;
    for at in node..from.nodes[node].end as usize {
        let mut copy = from.nodes[at].clone();
        copy.parent = copy.parent.filter(|_| at > node).map(moved);
        copy.end = moved(copy.end);
        copy.life = Life::Leaving { t: 0.0 };
        to.nodes.push(copy);
        to.target.push(from.target[at]);
        to.shown.push(from.shown[at]);
        to.boxes.push(from.boxes[at]);
        to.base.push(from.base[at]);
        to.was.push(None);
        to.glide.push(Vec2::ZERO);
        to.rects.push(from.rects[at]);
        to.clips.push(from.clips[at]);
        to.scales.push(1.0);
        to.opacities.push(1.0);
        to.lines.push(None);
        to.line_soft.push(0..0);
        to.measured.push(from.measured[at]);
    }
    ui.departures.push(Leaving {
        first,
        end: to.nodes.len() as u32,
        before,
        opacity: 1.0,
        scale: 1.0,
        done: false,
    });
}

const STACKS: &str = "
    stack a { width: 90; height: 90; fill: #0a0000; align: start start
        stack b { width: 50; height: 50; fill: #140000
            stack { width: 9; height: 9; fill: #1e0000 }
        }
        stack c { width: 50; height: 50; fill: #280000 }
    }
    stack d { width: 10; height: 10; fill: #320000 }";

/// Nodes are painted in the file's order, each under what's in it.
#[test]
fn pieces_are_in_the_file_s_order() {
    assert_eq!(reds(&painted(&laid(STACKS))), [10, 20, 30, 40, 50]);
}

/// What leaves is painted where it was: before the node it's kept before, or last. So it is however
/// the departures are ordered. One that's done isn't.
#[test]
fn leaving_subtrees_are_painted_where_they_were() {
    let mut ui = laid(STACKS);
    let [b, c, d] = ["b", "c", "d"].map(|name| named(&ui, name));
    let last = ui.tree.nodes.len() as u32;
    leave(&mut ui, b, c as u32);
    leave(&mut ui, d, last);
    assert_eq!(reds(&again(&mut ui)), [10, 20, 30, 20, 30, 40, 50, 50]);
    leave(&mut ui, c, 0);
    leave(&mut ui, d, c as u32);
    leave(&mut ui, c, 70_000);
    assert_eq!(
        reds(&again(&mut ui)),
        [40, 10, 20, 30, 20, 30, 50, 40, 50, 50, 40]
    );
    for gone in &mut ui.departures[1..] {
        gone.done = true;
    }
    ui.departures[0].opacity = 0.25;
    let paint = again(&mut ui);
    assert_eq!(reds(&paint), [10, 20, 30, 20, 30, 40, 50]);
    let alphas: Vec<f32> = panels(&paint).iter().map(|(_, alphas)| alphas[0]).collect();
    assert_eq!(alphas, [1.0, 1.0, 1.0, 0.25, 0.25, 1.0, 1.0]);
}

/// A hidden node isn't painted, nor one whose `leave` is over. A leaving one is.
#[test]
fn what_is_gone_is_not_painted() {
    let mut ui = laid(STACKS);
    let b = named(&ui, "b");
    for node in &mut ui.tree.nodes[b..b + 2] {
        node.shows = false;
    }
    assert_eq!(
        reds(&painted(&ui)),
        [10, 40, 50],
        "in a node that keeps its room"
    );
    for node in &mut ui.tree.nodes[b..b + 2] {
        node.life = Life::Leaving { t: 0.1 };
    }
    assert_eq!(reds(&painted(&ui)), [10, 20, 30, 40, 50]);
    ui.tree.nodes[b].life = Life::Gone;
    assert_eq!(
        reds(&painted(&ui)),
        [10, 30, 40, 50],
        "each by its own leave"
    );
}

/// Opacity multiplies down the tree into every color that a piece has, and nothing without any is
/// painted.
#[test]
fn opacity_is_in_every_color() {
    let mut ui = laid(
        "stack a { opacity: 0.5
            text b \"hi\" { opacity: 0.5; fill: #ffffff@0.8; border: 2 #ffffff@0.4
                shadow: 0 0 4 #000000; shine: 0.5 0.1 #ffffff; text.color: #ffffff@0.6
                text.outline: 0.05 #000000; text.shadow: 0 0.04 0.02 #000000@0.8
                text.glow: 10 #ffffff@0.2 }
            image { source: \"a.png\"; tint: #ffffff@0.4 }
        }",
    );
    let paint = painted(&ui);
    let pieces = paint.pieces.as_slice();
    let [
        Piece::Panel { colors: shadow, .. },
        Piece::Panel {
            colors,
            border_color,
            shine_color,
            ..
        },
        Piece::Panel { colors: glow, .. },
        Piece::Text { color, effects, .. },
        Piece::Image { tint, .. },
    ] = pieces
    else {
        panic!("{pieces:#?}");
    };
    assert_near([shadow[0].w; 4], [0.25; 4], "the shadow");
    assert_near(colors.map(|color| color.w), [0.2; 4], "the fill");
    let others = [border_color.w, shine_color.w, shine_color.x, glow[0].w];
    assert_near(
        others,
        [0.1, 0.25, 0.25, 0.05],
        "the border, the shine and the glow",
    );
    let text = [
        color.w,
        effects.outline_color.w,
        effects.shadow_color.w,
        tint.w,
    ];
    assert_near(text, [0.15, 0.25, 0.2, 0.2], "the text and the image");
    ui.tree.shown[0].opacity = 0.0;
    assert_eq!(again(&mut ui), Paint::default());
}

/// A shadow is a panel under its node, moved, larger by its blur and as soft.
#[test]
fn a_shadow_is_under_its_node() {
    let mut ui = laid(
        "stack a { anchor: start start; margin: 100; width: 80; height: 40; fill: #ffffff
            radius: 999
            shadow: 5 8 12 #000000@0.5 }",
    );
    let paint = painted(&ui);
    let [
        Piece::Panel {
            rect: under,
            radius,
            softness,
            colors,
            ..
        },
        Piece::Panel {
            rect,
            radius: own,
            softness: 0.0,
            ..
        },
    ] = paint.pieces.as_slice()
    else {
        panic!("{paint:#?}");
    };
    assert_eq!(*rect, area(100.0, 100.0, 80.0, 40.0));
    assert_eq!(*under, area(93.0, 96.0, 104.0, 64.0));
    assert_eq!((*radius, *softness, *own), (32.0, 12.0, 20.0));
    assert!((colors[0].w - 0.5).abs() < 0.01);
    ui.tree.shown[0].shadow = Vec3::NAN;
    assert_eq!(panels(&again(&mut ui)).len(), 1);
}

/// A clip comes before what it clips and once for a run of it, and none is left at the end. What's
/// outside its clip, or the view, isn't painted.
#[test]
fn what_is_outside_its_clip_is_not_painted() {
    let mut ui = laid(
        "style scroll { }
        stack far { anchor: start start; width: 10; height: 10; fill: #0a0000 }
        scroll list { anchor: start start; width: 100; height: 100; fill: #140000
            stack a { width: 50; height: 60; fill: #1e0000 }
            stack b { width: 50; height: 60; fill: #280000
                stack { width: 9; height: 9; fill: #320000 }
            }
            stack c { width: 50; height: 60; fill: #3c0000; shadow: 0 0 30 #460000 }
            text d \"past\"
        }
        stack after { width: 10; height: 10; fill: #500000 }",
    );
    let clips = |paint: &Paint| {
        let is_clip = |piece: &&Piece| matches!(piece, Piece::Clip(_));
        paint
            .pieces
            .iter()
            .filter(is_clip)
            .cloned()
            .collect::<Vec<_>>()
    };
    let paint = painted(&ui);
    // c's shadow reaches into the clip, though c doesn't.
    assert_eq!(reds(&paint), [10, 20, 30, 40, 50, 70, 80]);
    let room = area(0.0, 0.0, 100.0, 100.0);
    let around = [Piece::Clip(Some(room)), Piece::Clip(None)];
    assert_eq!(clips(&paint), around);
    assert_eq!(paint.pieces[2], around[0], "after the scroll's own panel");
    assert!(
        paint.text.is_empty(),
        "nor is a text that's outside written"
    );

    let far = named(&ui, "far");
    ui.tree.shown[far].offset.x = -10.0;
    ui.tree.target[far].offset.x = -10.0;
    let after = named(&ui, "after");
    ui.tree.nodes[after].life = Life::Gone;
    let paint = scroll_to(&mut ui, "list", 1e6);
    assert_eq!(reds(&paint), [20, 40, 70, 60]);
    assert_eq!(paint.pieces.last(), Some(&Piece::Clip(None)));
    assert_eq!(paint.text, "past");
}

const FADES: &str = "
    style scroll { }
    scroll list { anchor: start start; margin: 0 100 0 0; width: 200; height: 400; fade: 100
        stack a { width: 200; height: 80; fill: #ffffff; border: 2 #ffffff }
        text b \"ab\" { text.size: 50; margin: 0 20 }
        stack c { width: 200; height: 80; fill: #ffffff }
        stack { width: 1; height: 1000 }
    }";

/// Scrolls to `to`, or to the end, as motion holds it.
fn scroll_to(ui: &mut UiState, name: &str, to: f32) -> Paint {
    let list = named(ui, name);
    if let Widget::Scroll {
        at, to: end, most, ..
    } = &mut ui.tree.nodes[list].widget
    {
        *end = to.min(*most);
        *at = *end;
    }
    again(ui)
}

/// A scroll's edges fade what's in them: each corner of a panel by how far in it is, and a text at
/// its top and its bottom. An edge with nothing past it doesn't fade.
#[test]
fn a_scroll_fades_its_children_at_its_edges() {
    let mut ui = laid(FADES);
    // 1,260 units in 400 of room, from 100 to 500 down the view.
    let first = scroll_to(&mut ui, "list", 0.0);
    assert_near(panels(&first)[0].1, [1.0; 4], "at the top");
    let some = scroll_to(&mut ui, "list", 50.0);
    // `a` is from 50 above the edge to 30 below. Half the fade's length is past it.
    assert_near(panels(&some)[0].1, [0.5, 0.5, 0.65, 0.65], "half as faint");
    let more = scroll_to(&mut ui, "list", 120.0);
    let text = |paint: &Paint| {
        paint.pieces.iter().find_map(|piece| match piece {
            Piece::Text { fade, color, .. } => Some((*fade, color.w)),
            _ => None,
        })
    };
    // `b` is 60 tall, from 20 above the edge.
    let (fade, alpha) = text(&more).expect("b");
    assert_near([fade[0], fade[1], alpha, 1.0], [0.0, 0.4, 1.0, 1.0], "b");
    // `c`, 80 tall, is from 60 to 140 below the edge.
    assert_near(panels(&more)[0].1, [0.6, 0.6, 1.0, 1.0], "c");
    let Some(Piece::Panel { border_color, .. }) = some.pieces.get(1) else {
        panic!("a: {some:#?}");
    };
    assert!((border_color.w - 0.575).abs() < 1e-4, "its corners' mean");
    let fourth = ui.tree.nodes.len() - 2;
    ui.tree.shown[fourth].fill = [Vec4::ONE; 4];
    let last = scroll_to(&mut ui, "list", 1e6);
    let (rect, alphas) = panels(&last)[0];
    assert_eq!(rect.end().y, 500.0);
    assert_near([alphas[2], alphas[3], 1.0, 1.0], [1.0; 4], "at the bottom");
}

/// Across, the corners of each side fade, a text by both of its ends at once, and an image by one
/// alpha.
#[test]
fn a_scroll_across_fades_left_and_right() {
    let mut ui = laid(
        "style scroll { }
        scroll list { anchor: start start; axis: across; width: 400; height: 60; fade: 100
            stack a { width: 80; height: 60; fill: #ffffff }
            text b \"ab\" { text.size: 40 }
            image c { source: \"a.png\"; width: 40; height: 20 }
            stack { width: 1000; height: 1 }
        }",
    );
    let paint = scroll_to(&mut ui, "list", 100.0);
    // `a` is gone by now, `b` is from -20 to 20, and `c` from 20 to 60.
    let [_, Piece::Text { fade, .. }, Piece::Image { tint, .. }, _] = paint.pieces.as_slice()
    else {
        panic!("{paint:#?}");
    };
    assert_near(
        [fade[0], fade[1], tint.w, 0.4],
        [0.1, 0.1, 0.4, 0.4],
        "b and c",
    );
    let paint = scroll_to(&mut ui, "list", 30.0);
    // Only 30 is past the edge, so a piece at it has 0.7 left.
    assert_near(panels(&paint)[0].1, [0.7, 0.85, 0.7, 0.85], "a");
}

/// A panel much taller than the fade, with both ends outside, still shows. Scrolls in scrolls each
/// fade what's in them.
#[test]
fn a_tall_panel_does_not_fade_away() {
    let mut ui = laid(
        "style scroll { }
        scroll list { anchor: start start; width: 200; height: 400; fade: 50
            stack tall { width: 200; height: 1000; fill: #ffffff }
        }",
    );
    let paint = scroll_to(&mut ui, "list", 300.0);
    assert_near(panels(&paint)[0].1, [0.9; 4], "a tenth of it is in a fade");
    let mut ui = laid(
        "style scroll { }
        scroll outer { anchor: start start; width: 200; height: 400; fade: 100
            scroll inner { axis: across; width: 100; height: 20; fade: 20
                stack a { width: 20; height: 20; fill: #ffffff }
                stack { width: 500; height: 1 }
            }
            stack { width: 1; height: 1000 }
        }",
    );
    scroll_to(&mut ui, "inner", 10.0);
    let paint = scroll_to(&mut ui, "outer", 10.0);
    // Across, half of the inner fade is past its edge. Down, a tenth of the outer's, and `a` ends a
    // tenth of the way into it.
    assert_near(panels(&paint)[0].1, [0.45, 0.675, 0.455, 0.6825], "both");
}

/// What leaves a scroll keeps the fade it had there, as one alpha, with the opacity above it.
#[test]
fn what_is_above_a_node_fades_it() {
    let mut ui = laid(&FADES.replace("fade: 100", "fade: 100; opacity: 0.5"));
    scroll_to(&mut ui, "list", 120.0);
    let alphas = ["c", "list"].map(|name| opacity_above(&ui.tree, named(&ui, name)));
    // `c` is from 60 to 140 into a fade of 100, so 0.6 of it shows at its top.
    assert_near(
        [alphas[0], alphas[1], 1.0, 1.0],
        [0.4, 1.0, 1.0, 1.0],
        "c and the list",
    );
    ui.tree.laid = crate::layout::Laid::default();
    assert_eq!(opacity_above(&ui.tree, named(&ui, "c")), 1.0);
}

/// An image is whole in its box, covers it, or is stretched over it. A picture keeps its corners'
/// size and stretches between them.
#[test]
fn images_fit_their_boxes() {
    // Textures are 64 by 32 here.
    let image = |props: &str| {
        let file = format!("image it {{ source: \"a.png\"; anchor: start start; {props} }}");
        let paint = painted(&laid(&file));
        match paint.pieces.as_slice() {
            [Piece::Image { rect, uv, .. }] => (*rect, *uv),
            pieces => panic!("{pieces:#?}"),
        }
    };
    let whole = [Vec2::ZERO, Vec2::ONE];
    let size = "width: 110; height: 110; padding: 5";
    assert_eq!(image(size), (area(5.0, 30.0, 100.0, 50.0), whole));
    let cover = [Vec2::new(0.25, 0.0), Vec2::new(0.75, 1.0)];
    let covers = format!("{size}; fit: cover");
    assert_eq!(image(&covers), (area(5.0, 5.0, 100.0, 100.0), cover));
    let stretches = format!("{size}; fit: stretch");
    assert_eq!(image(&stretches), (area(5.0, 5.0, 100.0, 100.0), whole));
    assert!(
        painted(&laid(
            "image { source: \"nothing.png\"; width: 9; height: 9 }"
        ))
        .pieces
        .is_empty()
    );

    let nine = |slice: &str| {
        let file = format!(
            "stack it {{ anchor: start start; width: 100; height: 50; tint: #ffffff@0.4
                fill: image \"a.png\" {slice}; border: 2 #ffffff }}"
        );
        painted(&laid(&file)).pieces
    };
    let pieces = nine("slice 0.25 10");
    assert_eq!(pieces.len(), 10, "nine, then the border over them");
    let images: Vec<_> = pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Image { rect, uv, tint, .. } => Some((*rect, *uv, tint.w)),
            _ => None,
        })
        .collect();
    assert_eq!(images[0].0, area(0.0, 0.0, 10.0, 10.0));
    assert_eq!(images[0].1, [Vec2::ZERO, Vec2::splat(0.25)]);
    assert_eq!(images[4].0, area(10.0, 10.0, 80.0, 30.0));
    assert_eq!(images[4].1, [Vec2::splat(0.25), Vec2::splat(0.75)]);
    assert_eq!(images[8].0, area(90.0, 40.0, 10.0, 10.0));
    assert!(
        images
            .iter()
            .all(|(_, _, alpha)| (alpha - 0.4).abs() < 0.01)
    );
    let covered: f32 = images
        .iter()
        .map(|(rect, ..)| rect.size.element_product())
        .sum();
    assert_eq!(covered, 5000.0);
    assert_eq!(nine("").len(), 2, "whole");
    // Corners wider than half of it meet in its middle, with nothing between them.
    assert_eq!(nine("slice 0.5 400").len(), 7);
}

/// A mask draws its alpha in `tint`, with the node's shine and reveal. Covering its box, it's cut
/// by a clip. What isn't a mask is revealed by a clip.
#[test]
fn a_mask_takes_the_shine_and_the_reveal() {
    let file = |props: &str| {
        format!(
            "image it {{ source: \"a.png\"; anchor: start start; width: 100; height: 100
                tint: #ffffff; fill: #0a0000; shine: 0.3 0.1 #ffffff; reveal: 0.5; {props} }}"
        )
    };
    let paint = painted(&laid(&file("mask: true")));
    let [
        Piece::Panel {
            shine: behind,
            reveal: 1.0,
            mask: None,
            ..
        },
        Piece::Panel {
            rect,
            shine,
            reveal: 0.5,
            mask: Some(ImageId(0)),
            colors,
            ..
        },
    ] = paint.pieces.as_slice()
    else {
        panic!("{paint:#?}");
    };
    assert_eq!(*rect, area(0.0, 25.0, 100.0, 50.0));
    assert_eq!((*shine, *behind), (Vec2::new(0.3, 0.1), Vec2::ZERO));
    assert_eq!(colors[0], Vec4::ONE);

    let paint = painted(&laid(&file("mask: true; fit: cover")));
    let [_, clip, Piece::Panel { rect, .. }, Piece::Clip(None)] = paint.pieces.as_slice() else {
        panic!("{paint:#?}");
    };
    assert_eq!(*clip, Piece::Clip(Some(area(0.0, 0.0, 100.0, 100.0))));
    assert_eq!(*rect, area(-50.0, 0.0, 200.0, 100.0));

    let paint = painted(&laid(&file("")));
    let [
        Piece::Panel { reveal: 0.5, .. },
        clip,
        Piece::Image { .. },
        _,
    ] = paint.pieces.as_slice()
    else {
        panic!("{paint:#?}");
    };
    assert_eq!(*clip, Piece::Clip(Some(area(0.0, 25.0, 50.0, 50.0))));
    assert!(
        painted(&laid(&file("").replace("0.5", "0")))
            .pieces
            .is_empty()
    );
}

/// A text is one piece at the point its box is aligned to, over its glow. Its size takes its scale,
/// and what's revealed of it is whole characters.
#[test]
fn a_text_is_one_piece() {
    let mut ui = laid(
        "style middle { align: start center }
        text it \"né à\" { style: middle; anchor: start start; width: 200; height: 100
            padding: 10 20
            text.align: end; text.size: 20; text.tracking: 0.5; reveal: 2
            text.font: serif; text.glow: 6 #ffffff }
        text broken \"one two\" { anchor: end start; wrap: true; width: 50; text.size: 20 }",
    );
    let paint = painted(&ui);
    let [
        Piece::Panel {
            rect,
            radius,
            softness,
            ..
        },
        Piece::Text {
            at,
            text,
            font,
            size,
            align,
            effects,
            fade,
            shown,
            ..
        },
        Piece::Text {
            text: second,
            shown: None,
            ..
        },
    ] = paint.pieces.as_slice()
    else {
        panic!("{paint:#?}");
    };
    // Four letters of 20 with their tracking, 24 tall, at the right and in the middle.
    assert_eq!(*at, Vec2::new(190.0, 50.0));
    assert_eq!(*align, [Align::End, Align::Center]);
    assert_eq!((*size, effects.tracking, *fade), (20.0, 0.5, [1.0; 2]));
    assert_ne!(*font, FontId::DEFAULT);
    let said = |range: &std::ops::Range<u32>| &paint.text[range.start as usize..range.end as usize];
    assert_eq!((said(text), *shown), ("né à", Some(3)));
    assert_eq!(said(second), "one\ntwo");
    assert_eq!(*rect, area(104.0, 32.0, 92.0, 36.0));
    assert_eq!((*radius, *softness), (18.0, 18.0));

    let it = named(&ui, "it");
    ui.tree.shown[it].scale = 2.0;
    ui.tree.target[it].scale = 2.0;
    let paint = again(&mut ui);
    let Some(Piece::Text { at, size, .. }) = paint.pieces.get(1) else {
        panic!("{paint:#?}");
    };
    assert_eq!((*at, *size), (Vec2::new(280.0, 50.0), 40.0));
    for (reveal, pieces) in [(Some(0), 1), (Some(9), 3), (None, 3)] {
        if let Widget::Text { reveal: shown, .. } = &mut ui.tree.nodes[it].widget {
            *shown = reveal;
        }
        assert_eq!(painted(&ui).pieces.len(), pieces, "{reveal:?}");
    }
}

/// A text that runs right to left starts at its box's right, and ends at its left.
///
/// The host lays it out from its start side too, so its align goes as given.
#[test]
fn a_right_to_left_text_starts_on_the_right() {
    let ui = laid(
        "column { anchor: start start
            text start \"\u{5e9}\u{5dc}\u{5d5}\u{5dd}\" { width: 200; text.size: 20 }
            text end \"\u{5e9}\u{5dc}\u{5d5}\u{5dd}\" { width: 200; text.size: 20; text.align: end }
            text latin \"Shalom\" { width: 200; text.size: 20 } }",
    );
    let paint = painted(&ui);
    let texts = paint.pieces.iter().filter_map(|piece| match piece {
        Piece::Text { at, align, .. } => Some((at.x, align[0])),
        _ => None,
    });
    let texts: Vec<_> = texts.collect();
    let [start, end, latin] = texts[..] else {
        panic!("{paint:#?}");
    };
    assert_eq!(start, (200.0, Align::Start), "its start on the right");
    assert_eq!(end, (0.0, Align::End), "its end on the left");
    assert_eq!(latin, (0.0, Align::Start));
}

/// A border is a pixel at least, whole pixels while its node is still, and scales with it.
#[test]
fn a_border_is_never_thinner_than_a_pixel() {
    for (height, border, pixels) in [
        (720.0, 1.0, 1.0),
        (720.0, 0.1, 1.0),
        (720.0, 2.0, 1.0),
        (720.0, 3.0, 2.0),
        (1080.0, 1.0, 1.0),
        (1440.0, 1.0, 1.0),
        (1440.0, 2.0, 3.0),
        (2160.0, 0.2, 1.0),
        (2160.0, 1.0, 2.0),
    ] {
        let file = format!("stack it {{ width: 50; height: 50; border: {border} #ffffff }}");
        let mut ui = laid(&file);
        ui.pixel = height / 1080.0;
        let thick = |paint: &Paint| match paint.pieces.as_slice() {
            [Piece::Panel { border, .. }] => border * height / 1080.0,
            pieces => panic!("{pieces:#?}"),
        };
        let is = thick(&again(&mut ui));
        assert!((is - pixels).abs() < 1e-4, "{border} at {height}: {is}");
        ui.tree.shown[0].scale = 0.01;
        assert!(
            thick(&again(&mut ui)) > 0.999,
            "{border} at {height}, small"
        );
    }
    let mut ui = laid("stack it { width: 50; height: 50; border: 0 #ffffff }");
    assert!(again(&mut ui).pieces.is_empty());
}

/// A field draws its selection, then its text, then its caret, inside itself, and only with the
/// focus. Its hint is there only while nothing's typed.
#[test]
fn a_field_paints_what_it_is_doing() {
    use crate::node::States;
    let file = "
        style f { text.size: 20
            part hint { text.size: 20 }
            part caret { fill: #0a0000 } part selection { fill: #140000 } }
        field it \"abc\" { style: f; width: 100; hint: \"name\" }";
    let mut ui = laid(file);
    let kinds = |paint: &Paint| -> Vec<&str> {
        let kind = |piece: &Piece| match piece {
            Piece::Clip(Some(_)) => "clip",
            Piece::Clip(None) => "all",
            Piece::Panel { .. } => "panel",
            Piece::Image { .. } => "image",
            Piece::Text { .. } => "text",
        };
        paint.pieces.iter().map(kind).collect()
    };
    let paint = painted(&ui);
    assert_eq!(kinds(&paint), ["clip", "text", "all"]);
    assert_eq!(paint.text, "abc");
    ui.tree.nodes[0].states = States::FOCUS;
    if let Widget::Field { caret, .. } = &mut ui.tree.nodes[0].widget {
        *caret = 2;
    }
    lay_out(
        &mut ui.tree,
        &mut Host::default(),
        Vec2::new(1920.0, 1080.0),
    );
    let paint = again(&mut ui);
    assert_eq!(kinds(&paint), ["clip", "panel", "text", "panel", "all"]);
    assert_eq!(reds(&paint), [20, 10]);
    let ui = laid(&file.replace("\"abc\"", ""));
    assert_eq!(painted(&ui).text, "name");
}

/// Painting a warmed tree, leaving nodes and all, allocates nothing, and a tree that was never laid
/// out paints nothing.
#[test]
fn painting_allocates_nothing() {
    for text in [
        include_str!("../../tests/files/settings.ui"),
        include_str!("../../tests/files/shop.ui"),
        include_str!("../../tests/files/hud.ui"),
    ] {
        let mut ui = laid(text);
        for node in (0..ui.tree.nodes.len()).rev().step_by(3) {
            leave(&mut ui, node, node as u32);
        }
        let mut paint_list = again(&mut ui);
        assert!(paint_list.pieces.len() > 10);
        let first = paint_list.clone();
        let (allocations, ()) = counted(|| {
            for _ in 0..3 {
                paint_list.clear();
                settle(&mut ui.tree, 1.0);
                settle(&mut ui.leaving, 1.0);
                paint(&ui, &mut paint_list);
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(paint_list, first, "the same each time");
    }
    assert_eq!(painted(&grow(STACKS)), Paint::default());
}

/// Scrolling a painted tree to more pieces and longer texts than it showed allocates nothing, and
/// counts as much at most: what's in view moves.
#[test]
fn scrolling_to_more_than_it_showed_allocates_nothing() {
    let row = |n: usize| {
        let fill = if n > 15 {
            "; fill: #ffffff; shadow: 0 0 4 #000000"
        } else {
            ""
        };
        format!("text \"{}\" {{ text.size: 50{fill} }}\n", "a".repeat(n))
    };
    let rows: String = (1..=30).map(row).collect();
    // Rows 60 tall in 210 of room: 4 show at the top, and 4 filled and shadowed at the end, more
    // than twice the top's pieces and text.
    let mut ui = laid(&format!(
        "style scroll {{ }}
        scroll list {{ anchor: start start; width: 1000; height: 210
            {rows}
        }}"
    ));
    let mut into = scroll_to(&mut ui, "list", 0.0);
    let top = into.clone();
    scroll_to(&mut ui, "list", 1e6);
    let (allocations, ()) = counted(|| {
        into.clear();
        paint(&ui, &mut into);
    });
    assert!(
        into.pieces.len() > 2 * top.pieces.len(),
        "{:#?}",
        into.pieces
    );
    assert!(into.text.len() > 2 * top.text.len(), "{}", into.text);
    assert_eq!(allocations, 0);
    assert_eq!(into.most, top.most);
}

/// No look panics or paints what isn't a number where a piece goes.
#[test]
fn hostile_looks_paint_finite_rectangles() {
    for number in [0.0, -1.0, 1e38, f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
        for text in [FADES, include_str!("../../tests/files/shop.ui")] {
            let mut ui = laid(text);
            let Tree { shown, nodes, .. } = &mut ui.tree;
            for (look, node) in shown.iter_mut().zip(nodes) {
                *look = Look {
                    radius: number,
                    border: number,
                    softness: number,
                    shadow: Vec3::splat(number),
                    shadow_color: Vec4::splat(number),
                    reveal: number,
                    glow: number,
                    glow_color: Vec4::ONE,
                    shine: Vec2::splat(number),
                    shine_color: Vec4::ONE,
                    ..*look
                };
                if let Widget::Image { natural, .. } = &mut node.widget {
                    *natural = Vec2::splat(number);
                }
                if node.role == Role::Written && node.kind == Kind::Stack {
                    look.scale = number;
                }
            }
            for piece in again(&mut ui).pieces {
                let finite = match piece {
                    Piece::Clip(clip) => clip.is_none_or(|clip| clip.end().is_finite()),
                    Piece::Panel {
                        rect,
                        radius,
                        softness,
                        border,
                        ..
                    } => rect.end().is_finite() && (radius + softness + border).is_finite(),
                    Piece::Image { rect, uv, .. } => {
                        rect.end().is_finite() && uv[0].is_finite() && uv[1].is_finite()
                    }
                    Piece::Text { at, size, .. } => at.is_finite() && size.is_finite(),
                };
                assert!(finite, "{number}: {piece:?}");
            }
        }
    }
}

/// `light` shows a node's own colors in nits, whatever the paper white: white past 1 where it's
/// brighter than the paper white. Its children, its shadow and an SDR display's colors stay.
#[test]
fn light_is_in_nits_whatever_the_paper_white() {
    let mut ui = laid(
        "stack lit { width: 100; height: 100; fill: #ffffff; light: 1000
            border: 2 #ffffff@0.5; shadow: 0 0 8 #ffffff
            stack child { width: 10; height: 10; fill: #ffffff }
            text says \"lit\" { light: 500 }
         }",
    );
    let whites = |ui: &UiState| {
        let mut whites = Vec::new();
        for piece in &painted(ui).pieces {
            match piece {
                Piece::Panel {
                    colors,
                    border_color,
                    ..
                } => whites.push((colors[0].x, colors[0].w, border_color.x)),
                Piece::Text { color, .. } => whites.push((color.x, color.w, 0.0)),
                _ => {}
            }
        }
        whites
    };
    // On an SDR display, every white is 1.
    let sdr = whites(&ui);
    assert_eq!(sdr.len(), 4, "the shadow, the fill, the child and the text");
    assert!(
        sdr.iter()
            .all(|&(white, alpha, _)| (white, alpha) == (1.0, 1.0))
    );
    for paper_white in [100.0, 250.0] {
        ui.ambient.paper_white = paper_white;
        let [shadow, fill, child, text] = whites(&ui)[..] else {
            panic!("four pieces");
        };
        assert_eq!(shadow, (1.0, 1.0, 0.0), "a shadow stays");
        let by = 1000.0 / paper_white;
        assert_eq!(
            fill,
            (by, 1.0, by),
            "the fill and the border, alphas as they were"
        );
        assert_eq!(child, (1.0, 1.0, 0.0), "a child has its own");
        assert_eq!(text, (500.0 / paper_white, 1.0, 0.0));
    }
    // The most is 10,000 nits, and a light that data gives is held to it.
    let ui = laid("stack { width: 10; height: 10; fill: #ffffff; light: 10000 }");
    assert_eq!(ui.tree.shown[0].light, 10_000.0);
}

/// Six nested fading scrolls compound every scroll's fade (not capped at four) and paint with zero
/// allocations once warm.
#[test]
fn six_nested_fading_scrolls_compound_and_allocate_nothing() {
    // Each scroll `s0..s5` is 200px tall with fade 100 and scrolled by 100 (`past[0] == 1.0`),
    // putting `item` at y = 50..100 inside every scroll's top fade.
    let scroll_names = ["s0", "s1", "s2", "s3", "s4", "s5"];
    let mut ui = laid(
        "scroll s0 { anchor: start start; width: 200; height: 200; fade: 100
             stack { width: 200; height: 100 }
             scroll s1 { width: 200; height: 200; fade: 100
                 stack { width: 200; height: 100 }
                 scroll s2 { width: 200; height: 200; fade: 100
                     stack { width: 200; height: 100 }
                     scroll s3 { width: 200; height: 200; fade: 100
                         stack { width: 200; height: 100 }
                         scroll s4 { width: 200; height: 200; fade: 100
                             stack { width: 200; height: 100 }
                             scroll s5 { width: 200; height: 200; fade: 100
                                 stack { width: 200; height: 150 }
                                 stack item { width: 100; height: 50; fill: #ffffff }
                                 stack { width: 200; height: 200 }
                             }
                             stack { width: 200; height: 200 }
                         }
                         stack { width: 200; height: 200 }
                     }
                     stack { width: 200; height: 200 }
                 }
                 stack { width: 200; height: 200 }
             }
             stack { width: 200; height: 200 }
         }",
    );
    for name in scroll_names {
        let at = named(&ui, name);
        let Widget::Scroll { at: pos, to, .. } = &mut ui.tree.nodes[at].widget else {
            panic!("scroll {name}");
        };
        *pos = 100.0;
        *to = 100.0;
    }
    settle(&mut ui.tree, 1.0);
    // Every scroll `s0..s5` sits at y = 0..200 and is scrolled by 100 (`past[0] == 1.0`).
    // `item` sits at y = 50..100 inside every scroll's 0..100 top fade: top alpha is 0.5 per
    // scroll, compounded across all 6 scrolls to 0.5^6 = 1/64, and bottom alpha is 1.0.
    let mut paint = Paint::default();
    super::paint(&ui, &mut paint);
    let expected_top = 1.0_f32 / 64.0;
    let item_panel = paint
        .pieces
        .iter()
        .find_map(|piece| match piece {
            Piece::Panel { colors, .. } => Some(*colors),
            _ => None,
        })
        .expect("item panel");
    assert_near(
        item_panel.map(|c| c.w),
        [expected_top, expected_top, 1.0, 1.0],
        "6-deep compounded scroll fade",
    );

    // Warmed paint allocates nothing.
    let (allocations, ()) = counted(|| {
        paint.clear();
        super::paint(&ui, &mut paint);
    });
    assert_eq!(allocations, 0);
}

/// Multi-span bidirectional selections paint one panel per visual span with `drew_within` intact
/// and zero steady-state allocations.
#[test]
fn multi_span_selection_paints_each_visual_run_without_allocating() {
    struct SplitMeasure(Host);
    impl crate::host::Measure for SplitMeasure {
        fn measure(
            &mut self,
            text: &str,
            font: FontId,
            size: f32,
            tracking: f32,
            line: f32,
        ) -> Vec2 {
            self.0.measure(text, font, size, tracking, line)
        }
        fn wrap(
            &mut self,
            text: &str,
            font: FontId,
            size: f32,
            tracking: f32,
            width: f32,
            into: &mut String,
        ) {
            self.0.wrap(text, font, size, tracking, width, into);
        }
        fn caret(&mut self, text: &str, font: FontId, size: f32, tracking: f32, at: usize) -> f32 {
            self.0.caret(text, font, size, tracking, at)
        }
        fn byte_at(&mut self, text: &str, font: FontId, size: f32, tracking: f32, x: f32) -> usize {
            self.0.byte_at(text, font, size, tracking, x)
        }
        fn selection(
            &mut self,
            _text: &str,
            _font: FontId,
            _size: f32,
            _tracking: f32,
            range: std::ops::Range<usize>,
            into: &mut Vec<(f32, f32)>,
        ) {
            into.clear();
            if range.start < range.end {
                into.push((10.0, 30.0));
                into.push((60.0, 90.0));
            }
        }
    }

    let mut ui = grow(
        "style f { text.size: 20; part selection { fill: #3366ff } }
         field it \"abc אבג\" { style: f; width: 200; anchor: start start }",
    );
    ui.tree.nodes[0].states = ui.tree.nodes[0]
        .states
        .with(crate::node::States::FOCUS, true);
    let Widget::Field { caret, from, .. } = &mut ui.tree.nodes[0].widget else {
        panic!("a field");
    };
    *from = 1;
    *caret = 5;
    let mut measure = SplitMeasure(Host::default());
    lay_out(&mut ui.tree, &mut measure, Vec2::new(1920.0, 1080.0));
    settle(&mut ui.tree, 1.0);

    let mut paint = Paint::default();
    super::paint(&ui, &mut paint);
    let sel_rects: Vec<Rect> = paint
        .pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Panel { rect, colors, .. } if colors[0].z > 0.5 && colors[0].x < 0.3 => {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(sel_rects.len(), 2, "two disjoint visual selection boxes");
    assert_eq!(sel_rects[0].at.x, 10.0);
    assert_eq!(sel_rects[0].size.x, 20.0);
    assert_eq!(sel_rects[1].at.x, 60.0);
    assert_eq!(sel_rects[1].size.x, 30.0);

    let (allocations, ()) = counted(|| {
        paint.clear();
        super::paint(&ui, &mut paint);
    });
    assert_eq!(allocations, 0);
}
