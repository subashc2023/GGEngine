//! What each widget does with a press, a step and a drag.

use gg_core::math::Vec2;

use super::focus::{self, Found};
use super::places::{bar_at, control_at, drag_bar, option_at};
use super::{
    Drag, changed, field, focused, let_go_held, part_of, refuse, release, sound, sound_back,
    step_code, takes_focus, tell, typing, works,
};
use crate::host::{By, Control, Edit, Frame, Input, UiEvent, Way};
use crate::node::{Kind, Part, Role, Widget};
use crate::style::{Cue, Event};
use crate::ui::{Held, HeldBy, Open, UiState};

/// Steps from a slider's `min` to its `max`, for one without a `step`.
const STEPS: f32 = 20.0;

/// How far past a widget's part a click still counts as on it, in canvas units: past the ends of a
/// slider's track, and around a stepper's arrow.
const REACH: f32 = 16.0;

/// How far the wheel goes to light the next of a drop-down's options, in canvas units: a line.
const LINE: f32 = 60.0;

/// A move `way`, a fresh one or a repeat of one that's held.
///
/// Left and right step the focused slider, stepper or drop-down, and move a text field's caret. Any
/// other move is the focus's. Where no control is beside a toggle, they turn it off and on, the way
/// its knob goes, and it refuses to go further: a control up at the view's corner isn't beside it.
pub(super) fn moved(ui: &mut UiState, way: Way, repeat: bool) -> Option<UiEvent> {
    let Some(at) = focused(ui) else {
        return focus::begin(ui);
    };
    let by = match way {
        Way::Left => -1,
        Way::Right => 1,
        Way::Up | Way::Down => 0,
    };
    let kind = ui.tree.nodes[at as usize].kind;
    if by != 0 {
        match kind {
            Kind::Slider => return slide(ui, at, by, repeat),
            Kind::Stepper | Kind::Dropdown => {
                return choose_by(ui, at, by, repeat, kind == Kind::Stepper && !repeat);
            }
            Kind::Field => {
                field::step(ui, at, by > 0, false);
                return None;
            }
            _ => {}
        }
    }
    let found = focus::find(ui, at, way, repeat);
    let turns = by != 0 && kind == Kind::Toggle;
    if let Found::To(to) = found
        && (!turns || focus::beside(&ui.tree, at, to, way))
    {
        return focus::move_to(ui, to);
    }
    if turns && !repeat {
        if ui.tree.nodes[at as usize].widget == (Widget::Toggle { on: by < 0 }) {
            return flip(ui, at);
        }
        refuse(ui, at);
        return None;
    }
    if let Found::End = found {
        refuse(ui, at);
    }
    None
}

/// Confirm went down, by a key or a pad, on the focused control. With no focus, the first control
/// takes it.
///
/// It answers at once, and holds the control pressed until it's let go.
pub(super) fn confirm(ui: &mut UiState, by: By) -> Option<UiEvent> {
    let Some(at) = focused(ui) else {
        return focus::begin(ui);
    };
    ui.input.drag = None;
    ui.held = Some(Held {
        node: at,
        by: HeldBy::Confirm(by),
    });
    act(ui, at, 1)
}

/// Does what a press of `node` does: a button is pressed, a toggle turns, a stepper goes on `by`
/// and round, a drop-down opens.
fn act(ui: &mut UiState, node: u32, by: i32) -> Option<UiEvent> {
    match ui.tree.nodes[node as usize].kind {
        Kind::Button | Kind::Field => press(ui, node),
        Kind::Toggle => {
            ui.pulses.push((node, Event::Press));
            flip(ui, node)
        }
        Kind::Stepper => {
            ui.pulses.push((node, Event::Press));
            choose_by(ui, node, by, false, true)
        }
        Kind::Dropdown => {
            open(ui, node);
            None
        }
        _ => None,
    }
}

/// Presses button or field `node`, whether or not it has the focus. One that stands for a control
/// gives what that control does, and Back sounds as Back.
pub(super) fn press(ui: &mut UiState, node: u32) -> Option<UiEvent> {
    let of = &ui.tree.nodes[node as usize];
    let written = ui.compiled.template.node(of.from);
    let control = written.shortcut.filter(|_| of.aside);
    let cue = match control {
        Some(Control::Back) => Cue::Back,
        _ => Cue::Press,
    };
    tell(ui, node, Event::Press, cue);
    Some(match control {
        Some(Control::Back) => UiEvent::Back,
        Some(Control::Alt) => UiEvent::Alt,
        Some(Control::Next) => UiEvent::Next(1),
        Some(Control::Previous) => UiEvent::Next(-1),
        _ => UiEvent::Pressed(ui.name_of(node)?.clone()),
    })
}

/// The pointer moved. It takes the focus along, or drags what it holds.
///
/// A text field has the focus only by a click, and keeps it as the pointer passes over the rest, so
/// typing goes on. While the pointer holds a control, no other takes the focus.
pub(super) fn pointed(ui: &mut UiState, frame: &mut Frame<'_>) -> Option<UiEvent> {
    let at = ui.pointer;
    ui.hover = at.and_then(|at| control_at(&ui.tree, at));
    if let Some(Held {
        node,
        by: HeldBy::Pointer,
    }) = ui.held
    {
        let at = at?;
        match ui.input.drag {
            Some(Drag::Slider { .. }) => return slide_to(ui, node, at.x),
            Some(Drag::Bar { from, at: was }) => {
                let axis = scroll_axis(ui, node)?;
                drag_bar(&mut ui.tree, node, was, at[axis] - from);
            }
            None if ui.tree.nodes[node as usize].kind == Kind::Field => {
                field::drag_to(ui, frame, node, at.x);
            }
            None => {}
        }
        return None;
    }
    let over = ui.hover.filter(|&over| takes_focus(&ui.tree, over))?;
    let field = ui.tree.nodes[over as usize].kind == Kind::Field;
    if ui.focus == Some(over) || field || typing(ui).is_some() {
        return None;
    }
    focus::point_to(ui, over)
}

fn scroll_axis(ui: &UiState, node: u32) -> Option<usize> {
    match ui.tree.nodes[node as usize].widget {
        Widget::Scroll { axis, .. } => Some(axis),
        _ => None,
    }
}

/// The main button went down. It holds what's under the pointer, which takes the focus if it can.
///
/// A press on a slider's track sets its value and drags it. One on a scroll's bar drags that.
pub(super) fn pressed(ui: &mut UiState, frame: &mut Frame<'_>) -> Option<UiEvent> {
    let at = ui.pointer?;
    let by = HeldBy::Pointer;
    ui.hover = control_at(&ui.tree, at);
    (ui.held, ui.input.drag) = (None, None);
    if let Some(node) = bar_at(&ui.tree, at) {
        let Widget::Scroll { axis, at: was, .. } = ui.tree.nodes[node as usize].widget else {
            return None;
        };
        ui.held = Some(Held { node, by });
        ui.input.drag = Some(Drag::Bar {
            from: at[axis],
            at: was,
        });
        return None;
    }
    // A click on no control takes the focus from a text field, as it would from a page's.
    let Some(over) = ui.hover else {
        if super::typing(ui).is_some() {
            focus::let_go(ui);
        }
        return None;
    };
    if !works(&ui.tree, over) {
        refuse(ui, over);
        return None;
    }
    let kind = ui.tree.nodes[over as usize].kind;
    let slides = kind == Kind::Slider && on_track(ui, over, at.x);
    if kind != Kind::Slider || slides {
        ui.held = Some(Held { node: over, by });
    }
    // Of a click that also sets a value, only the change is heard.
    let heard = ui.sounds.len();
    let focuses = ui.focus != Some(over) && takes_focus(&ui.tree, over);
    let focused = focuses.then(|| focus::point_to(ui, over)).flatten();
    if slides {
        ui.input.drag = Some(Drag::Slider { notch: i32::MIN });
        let after = ui.sounds.len();
        if let Some(slid) = slide_to(ui, over, at.x) {
            ui.sounds.drain(heard..after);
            return Some(slid);
        }
    }
    if kind == Kind::Field {
        field::click(ui, frame, over, at.x);
    }
    focused
}

/// The main button was let go. What it went down on is pressed, if the pointer is still over it.
pub(super) fn released(ui: &mut UiState) -> Option<UiEvent> {
    let held = ui.held.filter(|held| held.by == HeldBy::Pointer)?;
    (ui.held, ui.input.drag) = (None, None);
    let at = ui.pointer?;
    ui.hover = control_at(&ui.tree, at);
    if ui.hover != Some(held.node) {
        return None;
    }
    match ui.tree.nodes[held.node as usize].kind {
        // A click gave it the focus, and only a key presses it.
        Kind::Field => None,
        Kind::Stepper => {
            let by = arrow_at(ui, held.node, at)?;
            act(ui, held.node, by)
        }
        _ => act(ui, held.node, 1),
    }
}

/// Which way a click at `at` takes stepper `node`: back on its first arrow, on at its value and its
/// second, and neither on the rest of its row.
fn arrow_at(ui: &UiState, node: u32, at: Vec2) -> Option<i32> {
    let tree = &ui.tree;
    let inside = node + 1..tree.nodes[node as usize].end;
    inside.into_iter().find_map(|part| {
        let by = match tree.nodes[part as usize].role {
            Role::Part(Part::Arrow, 0) => -1,
            Role::Part(Part::Arrow | Part::Value, _) => 1,
            _ => return None,
        };
        let rect = tree.rects[part as usize].inside([-REACH; 4]);
        rect.contains(at).then_some(by)
    })
}

/// Whether `x` is along slider `node`'s track, and not on a label in its row.
fn on_track(ui: &UiState, node: u32, x: f32) -> bool {
    let Some(track) = part_of(&ui.tree, node, Part::Track) else {
        return true;
    };
    let track = ui.tree.rects[track as usize];
    (track.at.x - REACH..=track.end().x + REACH).contains(&x)
}

/// Steps slider `node` to the next point of its steps, which count from its `min`. One that's
/// code's gives code the step.
///
/// Past the last point it goes to `max`. Off the points, it goes to the nearest that way. A value
/// within 1e-5 of a step of a point counts as on it, because floats can't hold them exactly.
fn slide(ui: &mut UiState, node: u32, by: i32, repeat: bool) -> Option<UiEvent> {
    let Widget::Slider {
        min,
        max,
        step,
        value,
        by_code,
    } = ui.tree.nodes[node as usize].widget
    else {
        return None;
    };
    if by_code {
        return step_code(ui, node, by, repeat);
    }
    let step = if step > 0.0 {
        step
    } else {
        (max - min) / STEPS
    };
    let steps = (value - min) / step;
    let point = match by > 0 {
        true => (steps + 1e-5).floor() + 1.0,
        false => (steps - 1e-5).ceil() - 1.0,
    };
    let to = (min + point * step).min(max).max(min);
    if !set_slider(ui, node, to) {
        refuse(ui, node);
        return None;
    }
    changed(ui, node, true)
}

/// Takes slider `node` to its end, or its start, for `edit`.
pub(super) fn to_end(ui: &mut UiState, node: u32, edit: Edit) -> Option<UiEvent> {
    let Widget::Slider { min, max, .. } = ui.tree.nodes[node as usize].widget else {
        return None;
    };
    let to = match edit {
        Edit::Home => min,
        Edit::End => max,
        _ => return None,
    };
    set_slider(ui, node, to).then(|| changed(ui, node, true))?
}

/// Takes slider `node` to where `x` is along its track: its nearest step, or `max` if that's
/// nearer.
///
/// A drag is heard at each step, and without steps at each twentieth of the way.
fn slide_to(ui: &mut UiState, node: u32, x: f32) -> Option<UiEvent> {
    let Widget::Slider { min, max, step, .. } = ui.tree.nodes[node as usize].widget else {
        return None;
    };
    let track = part_of(&ui.tree, node, Part::Track).unwrap_or(node);
    let track = ui.tree.rects[track as usize];
    if track.size.x <= 0.0 {
        return None;
    }
    let along = ((x - track.at.x) / track.size.x).clamp(0.0, 1.0);
    let value = min + along * (max - min);
    let to = match step > 0.0 {
        true => {
            let point = (min + ((value - min) / step).round() * step).min(max);
            let end = max - value < (value - point).abs();
            if end { max } else { point }
        }
        false => value,
    };
    if !set_slider(ui, node, to) {
        return None;
    }
    let mut heard = true;
    if let Some(Drag::Slider { notch }) = &mut ui.input.drag
        && step <= 0.0
    {
        let now = (along * STEPS) as i32;
        heard = std::mem::replace(notch, now) != now;
    }
    changed(ui, node, heard)
}

/// Gives slider `node` the value `to`. False if it has it.
fn set_slider(ui: &mut UiState, node: u32, to: f32) -> bool {
    let Widget::Slider { value, .. } = &mut ui.tree.nodes[node as usize].widget else {
        return false;
    };
    to.is_finite() && std::mem::replace(value, to) != to
}

fn flip(ui: &mut UiState, node: u32) -> Option<UiEvent> {
    let Widget::Toggle { on } = &mut ui.tree.nodes[node as usize].widget else {
        return None;
    };
    *on = !*on;
    changed(ui, node, true)
}

/// How many options the stepper or drop-down `node` has, and the one chosen.
fn options(ui: &UiState, node: u32) -> (u32, u32) {
    match &ui.tree.nodes[node as usize].widget {
        Widget::Choice { options, choice } => (options.end - options.start, *choice),
        _ => (0, 0),
    }
}

/// Steps the choice of `node` by one, going round past an end if `round`. One without options gives
/// code the step.
fn choose_by(ui: &mut UiState, node: u32, by: i32, repeat: bool, round: bool) -> Option<UiEvent> {
    let (count, choice) = options(ui, node);
    if count == 0 {
        return step_code(ui, node, by, repeat);
    }
    let last = count - 1;
    let choice = choice.min(last);
    let to = match by > 0 {
        true if choice == last => round.then_some(0),
        true => Some(choice + 1),
        false if choice == 0 => round.then_some(last),
        false => Some(choice - 1),
    };
    match to.filter(|&to| to != choice) {
        Some(to) => choose(ui, node, to),
        None => {
            refuse(ui, node);
            None
        }
    }
}

fn choose(ui: &mut UiState, node: u32, to: u32) -> Option<UiEvent> {
    if let Widget::Choice { choice, .. } = &mut ui.tree.nodes[node as usize].widget {
        *choice = to;
    }
    changed(ui, node, true)
}

/// Opens drop-down `node` with its choice lit. The next update makes its options.
fn open(ui: &mut UiState, node: u32) {
    let (count, choice) = options(ui, node);
    if count == 0 {
        refuse(ui, node);
        return;
    }
    ui.open = Some(Open {
        node,
        lit: choice.min(count - 1),
        held: false,
    });
    (ui.held, ui.stale, ui.input.wheeled) = (None, true, 0.0);
    tell(ui, node, Event::Press, Cue::Press);
}

/// Closes the drop-down that's open, if one is.
pub(super) fn close(ui: &mut UiState) {
    if ui.open.take().is_some() {
        ui.stale = true;
    }
}

/// How many options are open for `open`: those built in the tree, or all of the drop-down's
/// before the next rebuild makes them.
fn open_count(ui: &UiState, open: Open) -> u32 {
    if let Some(node) = ui.tree.nodes.last()
        && node.control == Some(open.node)
        && let Role::Part(Part::Option, nth) = node.role
    {
        return u32::from(nth) + 1;
    }
    options(ui, open.node).0
}

/// What `input` does while drop-down `open` is open. It takes every input.
///
/// - Up, down and the wheel light another option, and so does the pointer over it. Layout scrolls a
///   list taller than the view to the one that's lit.
/// - Confirm chooses the lit one, and so does a click let go over it. Both close the options.
/// - Back closes them, and so does a click outside. Tab also moves the focus on.
pub(super) fn choosing(ui: &mut UiState, open: Open, input: Input<'_>) -> Option<UiEvent> {
    let pointed = ui.pointer.and_then(|at| option_at(&ui.tree, at));
    let light = |ui: &mut UiState, lit, held| {
        ui.open = Some(Open { lit, held, ..open });
        if lit != open.lit {
            sound(ui, open.node, Cue::Focus);
        }
    };
    match input {
        Input::Move { way, .. } => {
            let last = open_count(ui, open).saturating_sub(1);
            let lit = match way {
                Way::Up => open.lit.saturating_sub(1),
                Way::Down => (open.lit + 1).min(last),
                Way::Left | Way::Right => return None,
            };
            match lit == open.lit {
                true => refuse(ui, open.node),
                false => light(ui, lit, open.held),
            }
        }
        Input::Stop(way) => ui.input.stop(way),
        Input::Confirm { down: true, .. } => return pick(ui, open, open.lit),
        Input::Confirm { down: false, by } => release(ui, by),
        Input::Back => {
            close(ui);
            sound_back(ui);
        }
        Input::Tab { back } => {
            close(ui);
            return focus::tab(ui, back);
        }
        Input::Pointer(_) => {
            if let Some(lit) = pointed {
                light(ui, lit, open.held);
            }
        }
        Input::Click { down: true } => match pointed {
            Some(lit) => light(ui, lit, true),
            None => {
                close(ui);
                sound_back(ui);
            }
        },
        Input::Click { down: false } => match pointed {
            Some(option) if open.held => return pick(ui, open, option),
            _ => {
                ui.open = Some(Open {
                    held: false,
                    ..open
                })
            }
        },
        Input::Wheel(by) if by.y.is_finite() => {
            let last = open_count(ui, open).saturating_sub(1);
            let gone = ui.input.wheeled + by.y;
            let lines = (gone / LINE).trunc();
            ui.input.wheeled = gone - lines * LINE;
            let lit = (open.lit as f32 + lines).clamp(0.0, last as f32) as u32;
            light(ui, lit, open.held);
        }
        Input::Released => let_go_held(ui),
        Input::Next(_)
        | Input::Alt
        | Input::Page(_)
        | Input::Wheel(_)
        | Input::Typed(_)
        | Input::Paste(_)
        | Input::Edit(..) => {}
    }
    None
}

/// Chooses `option` of drop-down `open` and closes it.
fn pick(ui: &mut UiState, open: Open, option: u32) -> Option<UiEvent> {
    close(ui);
    let (count, choice) = options(ui, open.node);
    if option == choice || option >= count {
        tell(ui, open.node, Event::Press, Cue::Press);
        return None;
    }
    ui.pulses.push((open.node, Event::Press));
    choose(ui, open.node, option)
}
