//! What input does to a UI: the focus, presses, widgets' values and text editing, and the states
//! that follow.
//!
//! - [`places`]: where nodes are, what's under the pointer, and scrolls.
//! - [`focus`](mod@focus): where the focus goes by a move, by Tab, and when its node is gone.
//! - [`widgets`](mod@self::widgets): what each widget does with a press, a step and a drag.
//! - [`field`]: a text field's typing.

use crate::host::{By, Control, Device, Frame, Input, UiEvent, Way};
use crate::node::{Dirty, Follows, Highlight, Kind, Part, Role, States, Tree, Widget, mix};
use crate::style::{Cue, Event};
use crate::tree;
use crate::ui::{Held, HeldBy, Open, UiState};

mod field;
mod focus;
mod places;
mod widgets;

pub(crate) use focus::{focus, keep, rebuilt};
pub(crate) use places::{click_target, pointer_over};

/// How long a way is held before it repeats, in seconds.
const REPEATS_AFTER: f32 = 0.35;

/// The seconds between its repeats, at first and once it's held [`QUICKENS`] more.
const REPEATS_EVERY: [f32; 2] = [0.09, 0.045];

/// How long its repeats take to quicken, in seconds.
const QUICKENS: f32 = 1.0;

/// The most seconds of a frame that count as holding. The player may have let go in the middle of a
/// longer one.
const LONGEST: f32 = 0.1;

/// The most sounds that wait for a host to take them. It may be one that never does.
const MOST_SOUNDS: usize = 32;

/// What input keeps between events.
///
/// What outlives a rebuild is by a node's identity.
#[derive(Debug, Default)]
pub(crate) struct InputState {
    /// Which ways are down, by [`Way`].
    down: [bool; 4],
    repeating: Option<Repeating>,
    /// What each group last had focused: its identity, then its control's.
    remembered: Vec<(u64, u64)>,
    /// What last had the focus. The UI gets a focus again whenever it can, unless `loose`.
    had: Option<Had>,
    /// Whether a text field let go of the focus, by Back or by a click on no control. The UI then
    /// has none until a key, a pad, a click or code gives it one, so Back reaches what's below.
    loose: bool,
    /// The groups that trap the focus and have shown, the last on top, by identity, each with the
    /// control that had the focus before it.
    traps: Vec<(u64, Option<u64>)>,
    /// The node that code gave the focus while it couldn't take it.
    wished: Option<u64>,
    /// Whether the pointer was used last, not keys or a pad. Only then is what's under it `hover`.
    pointing: bool,
    /// Whether the focus is to be scrolled into view once layout has run.
    reveals: bool,
    /// What each highlight that follows the selected child is at, in order.
    chosen: Vec<Chosen>,
    drag: Option<Drag>,
    /// What the wheel went over open options since it last lit another, in canvas units.
    wheeled: f32,
    stepped: Option<Stepped>,
    /// Room for a text field's text as it's edited.
    typed: String,
}

/// The way that repeats.
#[derive(Clone, Copy, Debug)]
struct Repeating {
    way: Way,
    /// How long it's been held, and how long until it's due, in seconds.
    held: f32,
    due: f32,
}

/// What last had the focus.
#[derive(Clone, Copy, Debug)]
struct Had {
    ident: u64,
    /// Where it was, if it's gone from the tree: the node it was in, and the index it was before.
    gone: Option<(Option<u32>, u32)>,
}

/// The selected child that a highlight is at: the chosen tab of a row that scrolls.
#[derive(Clone, Copy, Debug)]
struct Chosen {
    ident: u64,
    /// Like [`InputState::reveals`], for it.
    reveals: bool,
}

/// What the pointer drags, beside [`UiState::held`].
#[derive(Clone, Copy, Debug)]
enum Drag {
    /// A slider's value. `notch` is the twentieth of the way it was last heard at.
    Slider { notch: i32 },
    /// A scroll by its bar: where the pointer was, and how far the scroll was then.
    Bar { from: f32, at: f32 },
}

/// A `Stepped` that code hasn't answered yet.
#[derive(Clone, Copy, Debug)]
struct Stepped {
    /// The widget's identity.
    ident: u64,
    /// The widget's [`imprint`] before the step.
    was: u64,
    /// How many more updates code has to answer.
    waits: u8,
}

/// The updates code has to answer a [`Stepped`]. Most does in the first.
const WAITS: u8 = 2;

/// Applies `input`, and asks for its sounds in [`UiState::sounds`]. At most one event comes of it.
pub(crate) fn apply(ui: &mut UiState, frame: &mut Frame<'_>, input: Input<'_>) -> Option<UiEvent> {
    drop_gone(ui);
    if let Input::Pointer(at) = input {
        let at = at.filter(|at| at.is_finite());
        // One that's told of again where it is didn't move, so it takes nothing from keys or a pad.
        if std::mem::replace(&mut ui.pointer, at) == at {
            return None;
        }
    }
    match input {
        Input::Pointer(_) | Input::Click { .. } | Input::Wheel(_) => ui.input.pointing = true,
        Input::Move { .. } | Input::Confirm { down: true, .. } | Input::Tab { .. } => {
            ui.input.pointing = false;
        }
        _ => {}
    }
    if let Input::Move { way, repeat: false } = input {
        ui.input.down[way as usize] = true;
        ui.input.repeat(way);
    }
    if let Some(open) = ui.open {
        return widgets::choosing(ui, open, input);
    }
    match input {
        Input::Move { way, repeat } => widgets::moved(ui, way, repeat),
        Input::Stop(way) => {
            ui.input.stop(way);
            None
        }
        Input::Confirm { down: true, by } => widgets::confirm(ui, by),
        Input::Confirm { down: false, by } => {
            release(ui, by);
            None
        }
        Input::Back if typing(ui).is_some() => {
            focus::let_go(ui);
            sound_back(ui);
            None
        }
        Input::Back => match focus::shortcut(ui, Control::Back) {
            Some(button) => widgets::press(ui, button),
            None => {
                sound_back(ui);
                Some(UiEvent::Back)
            }
        },
        Input::Next(by) => {
            let control = if by < 0 {
                Control::Previous
            } else {
                Control::Next
            };
            match focus::shortcut(ui, control) {
                Some(button) => widgets::press(ui, button),
                None => Some(UiEvent::Next(by)),
            }
        }
        Input::Alt => match focus::shortcut(ui, Control::Alt) {
            Some(button) => widgets::press(ui, button),
            None => Some(UiEvent::Alt),
        },
        Input::Tab { back } => focus::tab(ui, back),
        Input::Page(by) => {
            places::page(ui, by);
            None
        }
        Input::Pointer(_) => widgets::pointed(ui, frame),
        Input::Click { down: true } => widgets::pressed(ui, frame),
        Input::Click { down: false } => widgets::released(ui),
        Input::Wheel(by) => {
            places::wheel(ui, by);
            None
        }
        Input::Typed(text) => field::typed(ui, text),
        Input::Paste(text) => field::paste(ui, text),
        Input::Edit(edit, mods) => match focused(ui)? {
            at if ui.tree.nodes[at as usize].kind == Kind::Field => {
                field::edit(ui, at, edit, mods.shift)
            }
            at => widgets::to_end(ui, at, edit),
        },
        Input::Released => {
            let_go_held(ui);
            None
        }
    }
}

/// Step 3: gives each node the states that hold of it now ([`States`]), and marks for its style
/// each node whose style heeds one that changed ([`Sheet::heeds`](crate::style::Sheet::heeds)).
///
/// The first time it can, it gives the focus to the node the file names
/// ([`Template::focus`](crate::template::Template)), unless something had it before. If the focus's
/// node is gone, hidden or disabled, it moves the focus to one near it.
///
/// `UiState::ambient` is the frame's by now.
pub(crate) fn states(ui: &mut UiState) {
    drop_gone(ui);
    focus::keep(ui);
    // Open options are over everything.
    let pointer = ui.pointer.filter(|_| ui.open.is_none());
    ui.hover = pointer.and_then(|at| places::control_at(&ui.tree, at));
    hear_steps(ui);
    follow(ui);
    let device = match ui.ambient.device {
        Device::Keys => States::KEYS,
        Device::Pad(_) => States::PAD,
    };
    // The node's own. It has the rest of its control, or of the device.
    let flags = States(0xff00);
    let mut last = (None, States::NONE);
    for at in 0..ui.tree.nodes.len() {
        let node = &ui.tree.nodes[at];
        let control = node.control;
        if control != last.0 {
            last = (
                control,
                control.map_or(States::NONE, |control| of_control(ui, control)),
            );
        }
        let mut states = node.states & flags;
        if let Role::Part(part, nth) = node.role {
            if let Some(above) = node.parent.or(control) {
                states = ui.tree.nodes[above as usize].states & flags;
            }
            states |= match part {
                Part::Option => of_option(ui, control, u32::from(nth)),
                _ => last.1,
            };
        } else {
            states |= last.1;
        }
        states |= device;
        let node = &mut ui.tree.nodes[at];
        let changed = states.changed(node.states);
        node.states = states;
        // Only the field with the focus is scrolled to its caret.
        if node.kind == Kind::Field && changed.has(States::FOCUS) {
            ui.dirty |= Dirty::PLACE;
        }
        if ui.compiled.sheet.heeds(node.style) & changed != States::NONE {
            node.dirty |= Dirty::STYLE;
        }
        if node.dirty.has(Dirty::STYLE) {
            ui.motions.restyled.push(at as u32);
        }
    }
}

/// The states that the nodes of `control` have of it. Whether it's selected is the data's.
fn of_control(ui: &UiState, control: u32) -> States {
    let Some(node) = ui.tree.nodes.get(control as usize) else {
        return States::NONE;
    };
    let hover = ui.hover == Some(control);
    let held = ui.held.filter(|held| held.node == control);
    let press = held.is_some_and(|held| match held.by {
        HeldBy::Pointer => hover || ui.input.drag.is_some(),
        HeldBy::Confirm(_) => true,
    });
    let open = ui.open.is_some_and(|open| open.node == control);
    (node.states & States::SELECTED)
        .with(States::DISABLED, node.disabled)
        .with(States::PRESS, (press || open) && !node.disabled)
        .with(States::FOCUS, ui.focus == Some(control) && !node.disabled)
        .with(States::HOVER, hover && ui.input.pointing)
        .with(States::ON, node.widget == Widget::Toggle { on: true })
}

/// The states of option `nth` of drop-down `control`: `focus` if it's lit, `selected` if it's the
/// one chosen.
fn of_option(ui: &UiState, control: Option<u32>, nth: u32) -> States {
    let open = ui.open.filter(|open| Some(open.node) == control);
    let node = control.and_then(|control| ui.tree.nodes.get(control as usize));
    let chosen = match node.map(|node| &node.widget) {
        Some(Widget::Choice { choice, .. }) => *choice == nth,
        _ => false,
    };
    let lit = open.is_some_and(|open| open.lit == nth);
    States::NONE
        .with(States::FOCUS, lit)
        .with(States::PRESS, lit && open.is_some_and(|open| open.held))
        .with(States::SELECTED, chosen)
}

/// Puts each highlight at the control it follows, and gives its nodes that control.
///
/// One whose container has none stays at the last, where it fades out. Of highlights in each other,
/// only the innermost follows the focus.
fn follow(ui: &mut UiState) {
    let focus = focused(ui);
    let Tree {
        highlights, nodes, ..
    } = &mut ui.tree;
    let mut chosen = 0;
    for nth in 0..highlights.len() {
        let highlight = highlights[nth];
        let inside = highlight.of + 1..nodes[highlight.of as usize].end;
        let found = match highlight.follows {
            Follows::Selected => inside.clone().find(|&at| {
                let node = &nodes[at as usize];
                node.kind.is_control() && node.shows && node.states.has(States::SELECTED)
            }),
            Follows::Focus => focus.filter(|focus| {
                let inner = |other: &Highlight| {
                    other.follows == Follows::Focus
                        && inside.contains(&other.of)
                        && (other.of + 1..nodes[other.of as usize].end).contains(focus)
                };
                inside.contains(focus) && !highlights.iter().any(inner)
            }),
        };
        if highlight.follows == Follows::Selected
            && let Some(found) = found
        {
            let ident = nodes[found as usize].ident;
            let reveals = true;
            match ui.input.chosen.get_mut(chosen) {
                Some(was) if was.ident == ident => {}
                Some(was) => *was = Chosen { ident, reveals },
                None => ui.input.chosen.push(Chosen { ident, reveals }),
            }
            chosen += 1;
        }
        let child = found.or(highlight.child);
        highlights[nth].child = child;
        let own = highlight.node as usize..nodes[highlight.node as usize].end as usize;
        for node in &mut nodes[own] {
            node.control = child;
        }
    }
}

/// The way that's held, if it's due again after `dt` more seconds.
pub(crate) fn repeat(ui: &mut UiState, dt: f32) -> Option<Way> {
    let repeating = ui.input.repeating.as_mut()?;
    let dt = if dt > 0.0 { dt.min(LONGEST) } else { 0.0 };
    repeating.held += dt;
    repeating.due -= dt;
    if repeating.due > 1e-4 {
        return None;
    }
    let quick = ((repeating.held - REPEATS_AFTER) / QUICKENS).clamp(0.0, 1.0);
    let [slow, fast] = REPEATS_EVERY;
    let every = slow + (fast - slow) * quick;
    repeating.due += every;
    // What a slow frame missed isn't made up for.
    if repeating.due <= 1e-4 {
        repeating.due = every;
    }
    Some(repeating.way)
}

impl InputState {
    fn repeat(&mut self, way: Way) {
        self.repeating = Some(Repeating {
            way,
            held: 0.0,
            due: REPEATS_AFTER,
        });
    }

    /// Ends `way`. Another that's still down repeats from then on.
    fn stop(&mut self, way: Way) {
        self.down[way as usize] = false;
        if self.repeating.is_some_and(|repeating| repeating.way != way) {
            return;
        }
        self.repeating = None;
        let ways = [Way::Left, Way::Right, Way::Up, Way::Down];
        if let Some(way) = ways.into_iter().find(|&way| self.down[way as usize]) {
            self.repeat(way);
        }
    }
}

/// Lets go of everything held, as a UI is hidden or takes no more input. An open drop-down closes.
pub(crate) fn let_go(ui: &mut UiState) {
    let_go_held(ui);
    widgets::close(ui);
}

/// Lets go of everything held.
fn let_go_held(ui: &mut UiState) {
    (ui.held, ui.input.drag) = (None, None);
    (ui.input.down, ui.input.repeating) = ([false; 4], None);
    if let Some(open) = &mut ui.open {
        open.held = false;
    }
}

/// Lets go of what `by` confirmed.
fn release(ui: &mut UiState, by: By) {
    if ui.held.is_some_and(|held| held.by == HeldBy::Confirm(by)) {
        ui.held = None;
    }
}

/// Lets go of a control that's been hidden or disabled since, and closes such a drop-down.
fn drop_gone(ui: &mut UiState) {
    if let Some(Held { node, .. }) = ui.held {
        let holds = match ui.tree.nodes.get(node as usize) {
            Some(held) if held.kind == Kind::Scroll => held.shows,
            _ => works(&ui.tree, node),
        };
        if !holds {
            (ui.held, ui.input.drag) = (None, None);
        }
    } else {
        ui.input.drag = None;
    }
    if !options_open(ui) {
        widgets::close(ui);
    }
}

/// See [`UiInstance::takes`](crate::UiInstance::takes). Asked only of a UI that input reaches.
pub(crate) fn takes(ui: &UiState, input: &Input<'_>) -> bool {
    let over = || ui.pointer.is_some_and(|at| pointer_over(ui, at));
    let holds = || ui.held.is_some_and(|held| held.by == HeldBy::Pointer);
    match input {
        Input::Click { .. } => options_open(ui) || holds() || over(),
        Input::Wheel(_) => options_open(ui) || over(),
        Input::Move { .. }
        | Input::Stop(_)
        | Input::Confirm { by: By::Key, .. }
        | Input::Back
        | Input::Next(_)
        | Input::Alt
        | Input::Tab { .. }
        | Input::Page(_)
        | Input::Typed(_)
        | Input::Paste(_)
        | Input::Edit(..) => typing(ui).is_some(),
        Input::Confirm { by: By::Pad, .. } | Input::Pointer(_) | Input::Released => false,
    }
}

/// Whether `node` can be pressed: a button or a widget that shows and isn't disabled.
fn works(tree: &Tree, node: u32) -> bool {
    let node = tree.nodes.get(node as usize);
    node.is_some_and(|node| node.kind.is_control() && !node.disabled && node.shows)
}

/// Whether `node` can have the focus: it [`works`], and it doesn't stand for a control.
fn takes_focus(tree: &Tree, node: u32) -> bool {
    works(tree, node) && !tree.nodes[node as usize].aside
}

/// The control with the focus, while it can have it.
fn focused(ui: &UiState) -> Option<u32> {
    ui.focus.filter(|&focus| takes_focus(&ui.tree, focus))
}

/// The text field with the focus, if one has it.
fn typing(ui: &UiState) -> Option<u32> {
    focused(ui).filter(|&focus| ui.tree.nodes[focus as usize].kind == Kind::Field)
}

/// Whether a drop-down's options are open and take every input. False for one that's been hidden or
/// disabled since.
fn options_open(ui: &UiState) -> bool {
    ui.open
        .is_some_and(|Open { node, .. }| takes_focus(&ui.tree, node))
}

/// The first part `part` of the widget `node`.
fn part_of(tree: &Tree, node: u32, part: Part) -> Option<u32> {
    let inside = node + 1..tree.nodes.get(node as usize)?.end;
    inside.into_iter().find(|&at| {
        let found = &tree.nodes[at as usize];
        matches!(found.role, Role::Part(is, _) if is == part) && found.control == Some(node)
    })
}

/// Asks for the sound that `node`'s style gives for `cue`. False if it gives none: `none` is one.
fn sound(ui: &mut UiState, node: u32, cue: Cue) -> bool {
    let of = &ui.tree.nodes[node as usize];
    let Some(name) = ui.compiled.sheet.sound(of.style, of.states, cue) else {
        return false;
    };
    if let Some(sound) = name.and_then(|name| ui.handles.sound(name))
        && ui.sounds.len() < MOST_SOUNDS
    {
        ui.sounds.push(sound);
    }
    true
}

/// Asks for the sound of going back: the focus's, or that of the nearest node it's in that has one.
/// Without a focus, a top node's.
fn sound_back(ui: &mut UiState) {
    let mut at = focused(ui);
    while let Some(node) = at {
        if sound(ui, node, Cue::Back) {
            return;
        }
        at = ui.tree.nodes[node as usize].parent;
    }
    let mut top = 0;
    while let Some(node) = ui.tree.nodes.get(top as usize) {
        let (shows, end) = (node.shows, node.end);
        if shows && sound(ui, top, Cue::Back) {
            return;
        }
        top = end;
    }
}

/// Tells `node`'s pulses and the host of `event`.
fn tell(ui: &mut UiState, node: u32, event: Event, cue: Cue) {
    ui.pulses.push((node, event));
    sound(ui, node, cue);
}

/// Has `node` refuse what was asked. A way that's held asks no more.
fn refuse(ui: &mut UiState, node: u32) {
    ui.input.repeating = None;
    tell(ui, node, Event::Deny, Cue::Deny);
}

/// See [`UiInstance::answer`](crate::UiInstance::answer).
pub(crate) fn answer(ui: &mut UiState, done: bool) {
    let Some(node) = focused(ui) else {
        return;
    };
    match done {
        true => tell(ui, node, Event::Press, Cue::Press),
        false => refuse(ui, node),
    }
}

/// Tells of the widget `node`'s new value, which input gave it. `heard` says whether it has a
/// sound.
fn changed(ui: &mut UiState, node: u32, heard: bool) -> Option<UiEvent> {
    tree::touched(ui, node);
    ui.pulses.push((node, Event::Change));
    if heard {
        sound(ui, node, Cue::Change);
    }
    let name = ui.name_of(node)?.clone();
    Some(UiEvent::Changed(name, ui.value_of(node)?))
}

/// Gives code a step of the widget `node`, whose value is code's.
///
/// Whether it's heard as a change or a refusal is known only as code answers ([`hear_steps`]).
fn step_code(ui: &mut UiState, node: u32, by: i32, repeat: bool) -> Option<UiEvent> {
    let (ident, was) = (ui.tree.nodes[node as usize].ident, imprint(&ui.tree, node));
    let asked = ui.input.stepped;
    if repeat && asked.is_some_and(|s| s.ident == ident && s.was == was && s.waits < WAITS) {
        ui.input.stepped = None;
        refuse(ui, node);
        return None;
    }
    ui.input.stepped = Some(Stepped {
        ident,
        was,
        waits: WAITS,
    });
    let name = ui.name_of(node)?.clone();
    Some(UiEvent::Stepped { name, by, repeat })
}

/// Sounds the last [`Stepped`]: a change if its widget shows something else since, and a refusal if
/// it doesn't in time, as at the end of what code allows.
fn hear_steps(ui: &mut UiState) {
    let Some(stepped) = &mut ui.input.stepped else {
        return;
    };
    stepped.waits = stepped.waits.saturating_sub(1);
    let Stepped { ident, was, waits } = *stepped;
    let node = ui.tree.by_ident.get(&ident).copied();
    match node {
        Some(node) if imprint(&ui.tree, node) != was => tell(ui, node, Event::Change, Cue::Change),
        Some(_) if waits > 0 => return,
        Some(node) => refuse(ui, node),
        None => {}
    }
    ui.input.stepped = None;
}

/// A number for what the widget `node` shows: its value, and every text in it.
fn imprint(tree: &Tree, node: u32) -> u64 {
    let inside = node as usize..tree.nodes[node as usize].end as usize;
    tree.nodes[inside].iter().fold(0, |so_far, node| {
        let value = match node.widget {
            Widget::Slider { value, .. } => value.to_bits(),
            Widget::Choice { choice, .. } => choice,
            Widget::Toggle { on } => u32::from(on),
            _ => 0,
        };
        mix(mix(so_far, u64::from(value)), u64::from(node.text_version))
    })
}

/// Before layout: a focus that's in view is to stay there as what's around it grows, shrinks, comes
/// or goes, as with the player's text size. One that the player scrolled away from isn't followed.
/// So is the selected child that a highlight follows.
pub(crate) fn laying(ui: &mut UiState) {
    let focus = focused(ui).filter(|_| !ui.input.reveals);
    ui.input.reveals |= focus.is_some_and(|focus| places::in_view(&ui.tree, focus));
    for chosen in &mut ui.input.chosen {
        let node = ui.tree.by_ident.get(&chosen.ident);
        chosen.reveals |= node.is_some_and(|&node| places::in_view(&ui.tree, node));
    }
}

/// After layout: scrolls the selected and then the focus into view, each if that was asked for.
/// [`motion::travel`](crate::motion::travel) calls it.
pub(crate) fn laid(ui: &mut UiState) {
    for chosen in &mut ui.input.chosen {
        if std::mem::take(&mut chosen.reveals)
            && let Some(&node) = ui.tree.by_ident.get(&chosen.ident)
        {
            places::reveal(&mut ui.tree, node);
        }
    }
    if std::mem::take(&mut ui.input.reveals)
        && let Some(focus) = focused(ui)
    {
        places::reveal(&mut ui.tree, focus);
    }
}

#[cfg(test)]
mod tests;
