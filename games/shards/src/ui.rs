//! What the game draws on the view's canvas: the scores, the hint and the menu.

use std::fmt::Write as _;

use gg_engine::SessionPhase;
use gg_engine::prelude::*;

use crate::components::Match;
use crate::multiplayer::Relay;
use crate::{COLORS, Multiplayer};

/// The scores, in canvas units: their inset from the view's top corners, the em of a score, and
/// the em of its matches won below it.
const HUD_INSET: f32 = 40.0;
const SCORE_SIZE: f32 = 80.0;
const WINS_SIZE: f32 = 32.0;

/// The menu, in canvas units from the view's middle.
///
/// - `BUTTON`: each button's size.
/// - `FIRST_ITEM`: the first item's middle, above the view's.
/// - `ITEM_STEP`: the step down to each next item.
/// - `TITLE`: the title's middle.
pub(crate) const BUTTON: Vec2 = Vec2::new(440.0, 84.0);
const FIRST_ITEM: f32 = 50.0;
const ITEM_STEP: f32 = 104.0;
const TITLE: f32 = 180.0;

/// Draws each player's shards, and its matches won below them.
///
/// Each player's texts are in its color, in the top corner on its side, and grow toward the middle.
/// The middle is where the arena's Target says how many shards win. Each text is written into
/// `text`.
pub(crate) fn draw_scores(cx: &mut Context, found: &Match, font: Font, text: &mut String) {
    for (index, &color) in COLORS.iter().enumerate() {
        let (corner, inward) = if index == 0 {
            (Align::Start, 1.0)
        } else {
            (Align::End, -1.0)
        };
        let mut canvas = cx.canvas([corner, Align::Start]);
        let at = |down: f32| Mat4::from_translation(Vec3::new(inward * HUD_INSET, -down, 0.0));
        let style = |size: f32, alpha: f32| TextStyle {
            font: Some(font),
            size,
            color: Vec3::from(color).extend(alpha),
            align: [corner, Align::Start],
        };
        let write = |text: &mut String, value: u32, then: &str| {
            text.clear();
            write!(text, "{value}{then}").expect("a string takes any text");
        };
        write(text, found.scores[index], "");
        canvas.draw_text(at(HUD_INSET), text, &style(SCORE_SIZE, 1.0));
        let won = found.wins[index];
        write(text, won, if won == 1 { " WIN" } else { " WINS" });
        let below = HUD_INSET + SCORE_SIZE * 1.25;
        canvas.draw_text(at(below), text, &style(WINS_SIZE, 0.7));
    }
}

/// Draws the keys that open the menu, at the view's bottom.
pub(crate) fn draw_hint(cx: &mut Context, font: Font, menu: &Multiplayer) {
    let style = TextStyle {
        font: Some(font),
        size: 28.0,
        color: Vec4::new(1.0, 1.0, 1.0, 0.45),
        align: [Align::Center, Align::End],
    };
    let at = Mat4::from_translation(Vec3::new(0.0, 24.0, 0.0));
    let hint = match (menu.relay.as_ref(), cx.session().map(|s| s.phase())) {
        (None, _) => "ESC / START: MENU",
        (Some(Relay::Online), None) => "Esc / Start   •   Multiplayer   •   Play online",
        (Some(relay), None) if relay.can_host() => "Esc / Start   •   Multiplayer   •   Host game",
        (Some(_), None) => "Esc / Start   •   Multiplayer   •   Join game",
        (_, Some(SessionPhase::Waiting)) => "Player two disconnected   •   Esc / Start for menu",
        (_, Some(SessionPhase::Playing)) if cx.player() == Some(0) => {
            "Player 1   •   Esc / Start for menu"
        }
        (_, Some(SessionPhase::Playing)) => "Player 2   •   Esc / Start for menu",
        _ => "Reconnecting…   •   Esc / Start for menu",
    };
    let mut canvas = cx.canvas([Align::Center, Align::End]);
    canvas.draw_text(at, hint, &style);
}

/// Draws the menu in the view's middle: a dark panel, its title, and each item's button.
/// The button of item `focus` is lit in `lit`, linear RGB.
pub(crate) fn draw_menu(
    cx: &mut Context,
    font: Font,
    focus: usize,
    lit: [f32; 3],
    menu: &Multiplayer,
) {
    let session = cx.session().cloned();
    let screen = menu.panel(session.as_ref());
    let count = screen.items.len();
    let extra = if count == 4 { ITEM_STEP * 0.5 } else { 0.0 };
    let mut canvas = cx.canvas([Align::Center; 2]);
    let rect = |middle: Vec2, size: Vec2| {
        Mat4::from_translation(middle.extend(0.0)) * Mat4::from_scale(size.extend(1.0))
    };
    let filled = |color: Vec4| Sprite {
        color,
        ..Sprite::default()
    };
    let panel = filled(Vec4::new(0.01, 0.012, 0.02, 0.92));
    let width = if screen.help.is_empty() { 560.0 } else { 660.0 };
    canvas.draw_sprite(
        rect(Vec2::new(0.0, 10.0), Vec2::new(width, 480.0 + 2.0 * extra)),
        panel,
    );
    let style = |size: f32, color: Vec4| TextStyle {
        font: Some(font),
        size,
        color,
        align: [Align::Center; 2],
    };
    let at = |middle: Vec2| Mat4::from_translation(middle.extend(0.0));
    if screen.help.is_empty() {
        canvas.draw_text(
            at(Vec2::new(0.0, TITLE + extra)),
            screen.title,
            &style(64.0, Vec4::ONE),
        );
    } else {
        canvas.draw_text(
            at(Vec2::new(0.0, 193.0)),
            screen.title,
            &style(52.0, Vec4::ONE),
        );
        let y = if screen.code.is_none() && count < 3 {
            78.0
        } else {
            128.0
        };
        canvas.draw_text(
            at(Vec2::new(0.0, y)),
            screen.help,
            &style(26.0, Vec4::splat(0.84)),
        );
    }
    if let Some(code) = screen.code {
        let center = Vec2::new(0.0, FIRST_ITEM);
        canvas.draw_sprite(
            rect(center, Vec2::new(width - 96.0, 78.0)),
            filled(Vec4::new(0.05, 0.12, 0.21, 0.9)),
        );
        let (text, color) = if code.is_empty() {
            ("XXXX-XXXX-XXXX", Vec4::splat(0.55))
        } else {
            (code, Vec4::ONE)
        };
        canvas.draw_text(at(center), text, &style(38.0, color));
    }
    for (index, &(_, label)) in screen.items.iter().enumerate() {
        let middle = item_middle(index, count);
        let (fill, ink) = if index == focus.min(count - 1) {
            let ink = if menu.relay.is_some() {
                Vec4::new(0.01, 0.02, 0.04, 1.0)
            } else {
                Vec4::ONE
            };
            (Vec3::from(lit).extend(1.0), ink)
        } else {
            (
                Vec4::new(1.0, 1.0, 1.0, 0.06),
                Vec4::new(1.0, 1.0, 1.0, 0.7),
            )
        };
        canvas.draw_sprite(rect(middle, BUTTON), filled(fill));
        canvas.draw_text(at(middle), label, &style(36.0, ink));
    }
}

/// Item `index`'s middle on the canvas, from the view's middle.
pub(crate) fn item_middle(index: usize, count: usize) -> Vec2 {
    let shift = if count > 3 { 0.5 } else { count as f32 - 3.0 };
    Vec2::new(0.0, FIRST_ITEM + ITEM_STEP * (shift - index as f32))
}

/// The item whose button is at `at` on the canvas, from the view's middle.
pub(crate) fn item_at(at: Vec2, count: usize) -> Option<usize> {
    let over = |index| {
        (at - item_middle(index, count))
            .abs()
            .cmple(BUTTON / 2.0)
            .all()
    };
    (0..count).find(|&index| over(index))
}
