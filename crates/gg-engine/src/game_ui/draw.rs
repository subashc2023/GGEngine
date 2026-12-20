//! A UI's pieces, as gg-ui painted them, drawn on the view's canvas.

use std::mem;

use gg_core::math::{Mat4, Vec2};
use gg_renderer::{Panel, Room, Sprite};
use gg_ui::{Paint, Piece, Rect, TextLook};

use super::host::{self, Names};
use crate::assets::Assets;
use crate::canvas::Canvas;
use crate::{Align, TextEffects, TextStyle};

/// The anchor of the canvas that pieces are placed from: the view's top left.
pub(super) const ANCHOR: [Align; 2] = [Align::Start; 2];

/// What draws a piece, which starts a draw of its own after another's.
#[derive(Clone, Copy, PartialEq)]
enum By {
    Panel,
    Sprite,
    Glyph,
}

/// The most glyphs that [`draw`] makes room for, about 2 MB of draws: a UI holding one long text
/// would hold 24 MB for it.
const MOST_ROOM: usize = 1 << 14;

/// Draws `paint` on `canvas`, which starts at [`ANCHOR`]. Returns how many draws that takes (one
/// for each change of what draws or of the clip) and the [`Room`] reserved for it.
///
/// - An image that was removed since draws nothing.
/// - It first makes room for all `paint` holds at most ([`Paint::most`]), its glyphs to
///   [`MOST_ROOM`]. So a UI that scrolls to more than it drew before allocates nothing.
pub(super) fn draw(
    paint: &Paint,
    canvas: &mut Canvas<'_>,
    assets: &Assets,
    names: &Names,
    text_scratch: &mut String,
) -> (usize, Room) {
    let most = &paint.most;
    let room = Room {
        glyphs: most.glyphs.min(MOST_ROOM),
        texts: most.texts,
        panels: most.panels,
        sprites: most.images,
    };
    canvas.reserve(room, most.longest.min(MOST_ROOM));
    let (mut runs, mut last) = (0, None);
    let mut count = |by: Option<By>| {
        let was = mem::replace(&mut last, by);
        runs += usize::from(by.is_some() && by != was);
    };
    for piece in &paint.pieces {
        match piece {
            Piece::Clip(clip) => {
                canvas.set_clip(clip.map(corners));
                count(None);
            }
            Piece::Panel {
                rect,
                colors,
                radius,
                softness,
                border,
                border_color,
                shine,
                shine_color,
                reveal,
                mask,
            } => {
                let cut = mask.map(|mask| host::texture(assets, names, mask));
                // Its mask is gone.
                if cut == Some(None) {
                    continue;
                }
                let panel = Panel {
                    size: rect.size,
                    colors: *colors,
                    radius: *radius,
                    softness: *softness,
                    border: *border,
                    border_color: *border_color,
                    mask: cut.flatten(),
                    shine: *shine,
                    shine_color: *shine_color,
                    reveal: *reveal,
                };
                canvas.draw_panel(at(rect.middle()), &panel);
                count(Some(By::Panel));
            }
            Piece::Image {
                rect,
                image,
                tint,
                uv,
            } => {
                let Some(texture) = host::texture(assets, names, *image) else {
                    continue;
                };
                let sprite = Sprite {
                    color: *tint,
                    texture: Some(texture),
                    rect: *uv,
                    ..Sprite::default()
                };
                let over = at(rect.middle()) * Mat4::from_scale(rect.size.extend(1.0));
                canvas.draw_sprite(over, sprite);
                count(Some(By::Sprite));
            }
            Piece::Text {
                at: point,
                rest,
                text,
                soft_breaks,
                font,
                size,
                align,
                color,
                effects,
                fade,
                shown,
            } => {
                let raw = &paint.text[text.start as usize..text.end as usize];
                let soft = &paint.soft_breaks[soft_breaks.start as usize..soft_breaks.end as usize];
                let raw_shown = shown.map_or(raw.len(), |shown| shown as usize);
                let (text, shown) = if soft.is_empty() {
                    (raw, raw_shown)
                } else {
                    let adjusted = host::mark_soft_breaks(raw, soft, raw_shown, text_scratch);
                    (text_scratch.as_str(), adjusted)
                };
                let style = TextStyle {
                    font: host::font(*font),
                    size: *size,
                    color: *color,
                    align: align.map(aligned),
                };
                let (effects, rest) = (with(effects, *fade), (at(rest.0), rest.1));
                canvas.draw_moving_glyphs(at(*point), text, &style, &effects, shown, rest);
                count(Some(By::Glyph));
            }
        }
    }
    canvas.set_clip(None);
    (runs, room)
}

/// `point`, in canvas units from the view's top left and +Y down, on the canvas, +Y up.
fn on_canvas(point: Vec2) -> Vec2 {
    point * Vec2::new(1.0, -1.0)
}

fn at(point: Vec2) -> Mat4 {
    Mat4::from_translation(on_canvas(point).extend(0.0))
}

/// `rect` as the canvas has a clip: its least corner, then its greatest.
fn corners(rect: Rect) -> [Vec2; 2] {
    let [start, end] = [rect.at, rect.end()].map(on_canvas);
    [start.min(end), start.max(end)]
}

fn aligned(align: gg_ui::Align) -> Align {
    match align {
        gg_ui::Align::Start => Align::Start,
        gg_ui::Align::Center => Align::Center,
        gg_ui::Align::End => Align::End,
    }
}

/// `look` as the canvas draws it, its shadow's way down turned up, its box fading from `fade[0]` at
/// the top to `fade[1]` at the bottom.
fn with(look: &TextLook, fade: [f32; 2]) -> TextEffects {
    TextEffects {
        tracking: look.tracking,
        line: look.line,
        fade,
        outline: look.outline,
        outline_color: look.outline_color,
        shadow: on_canvas(look.shadow),
        shadow_softness: look.shadow_softness,
        shadow_color: look.shadow_color,
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec3;

    use super::*;

    /// A clip's corners are the least and the greatest on the canvas, where up is positive.
    #[test]
    fn a_clip_goes_from_its_least_corner_to_its_greatest() {
        let clip = Rect {
            at: Vec2::new(10.0, 20.0),
            size: Vec2::new(100.0, 50.0),
        };
        assert_eq!(
            corners(clip),
            [Vec2::new(10.0, -70.0), Vec2::new(110.0, -20.0)]
        );
        assert_eq!(
            at(clip.middle()).transform_point3(Vec3::ZERO),
            Vec3::new(60.0, -45.0, 0.0)
        );
    }
}
