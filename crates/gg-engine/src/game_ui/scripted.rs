//! What ticks set of a game's UIs by name, like scripts do (`gg.ui`).
//!
//! The sets are queued in the world and applied once the tick has run.
//!
//! A UI's state belongs to the run, not the world (the module's State). So a tick sets it but
//! never reads it. Each lockstep peer shows what its own ticks set. A tick runs alike with or
//! without a UI, headless included. A tick that runs again, like rollback's, sets the state again,
//! so the UI shows what the latest tick set.

use std::mem;
use std::ops::Range;
use std::sync::Arc;

use gg_core::{Error, Result};
use tracing::warn;

use super::{GameUi, UiValue, Widget, widgets};
use crate::{Context, World};

/// What a tick sets of a UI's node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UiSet<'a> {
    /// What it says, like [`GameUi::set_text`] sets it.
    Text(&'a str),
    /// Whether it shows, like [`GameUi::set_visible`] sets it.
    Visible(bool),
    /// Whether it's disabled, like [`GameUi::set_disabled`] sets it.
    Disabled(bool),
    /// A slider's number, or a drop-down's choice from 0.
    Number(f64),
    /// A toggle's value.
    On(bool),
    /// A text field's text.
    Typed(&'a str),
}

/// What a world's ticks set of UIs ([`World::set_ui`]), in order.
///
/// It is a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it.
#[derive(Clone, Default)]
pub(crate) struct Sets {
    sets: Vec<Queued>,
    /// The sets' texts, one after another, kept for their room.
    texts: String,
}

/// A set of node `node` of the UIs a layer added as `ui`.
///
/// Each name is shared with the VM that queued the set, so a set allocates nothing for its names.
#[derive(Clone, Debug, PartialEq)]
struct Queued {
    ui: Arc<str>,
    node: Arc<str>,
    to: To,
}

/// A [`UiSet`] whose text is a span of [`Sets::texts`].
#[derive(Clone, Debug, PartialEq)]
enum To {
    Text(Range<usize>),
    Visible(bool),
    Disabled(bool),
    Number(f64),
    On(bool),
    Typed(Range<usize>),
}

impl World {
    /// Queues `set` of node `node` of every UI a layer added as `ui` ([`Context::add_ui`]).
    ///
    /// The set applies once the tick has run, like scripts' sets do. What a UI shows never feeds
    /// the world, as the module doc says. A name no UI has, or a node that refuses the set, sets
    /// nothing. It warns once per UI and node as the set applies (`ui.no_ui`, or the codes of
    /// [`GameUi`]'s setters). Once the queue has held as many sets and as much text, it allocates
    /// nothing.
    pub(crate) fn set_ui(&mut self, ui: Arc<str>, node: Arc<str>, set: UiSet<'_>) {
        if self.resource::<Sets>().is_none() {
            self.insert_resource(Sets::default());
        }
        let sets = self.resource_mut::<Sets>().expect("inserted");
        let mut keep = |text: &str| {
            let from = sets.texts.len();
            sets.texts.push_str(text);
            from..sets.texts.len()
        };
        let to = match set {
            UiSet::Text(text) => To::Text(keep(text)),
            UiSet::Visible(visible) => To::Visible(visible),
            UiSet::Disabled(disabled) => To::Disabled(disabled),
            UiSet::Number(number) => To::Number(number),
            UiSet::On(on) => To::On(on),
            UiSet::Typed(text) => To::Typed(keep(text)),
        };
        sets.sets.push(Queued { ui, node, to });
    }

    /// The UI sets queued and not yet applied, with their texts. For tests.
    #[cfg(test)]
    pub(crate) fn ui_sets(&self) -> Vec<(&str, &str, UiSet<'_>)> {
        let Some(sets) = self.resource::<Sets>() else {
            return Vec::new();
        };
        let texts = &sets.texts;
        let set = |to: &To| match to {
            To::Text(span) => UiSet::Text(&texts[span.clone()]),
            To::Visible(visible) => UiSet::Visible(*visible),
            To::Disabled(disabled) => UiSet::Disabled(*disabled),
            To::Number(number) => UiSet::Number(*number),
            To::On(on) => UiSet::On(*on),
            To::Typed(span) => UiSet::Typed(&texts[span.clone()]),
        };
        let sets = sets.sets.iter();
        sets.map(|queued| (&*queued.ui, &*queued.node, set(&queued.to)))
            .collect()
    }
}

impl Context {
    /// Applies what the world's ticks set of UIs ([`World::set_ui`]), in order, and empties the
    /// queue.
    ///
    /// Allocates nothing that setting the same through [`GameUi`] wouldn't.
    pub(crate) fn set_queued_ui(&mut self) {
        let Some(sets) = self.ui_sets() else {
            return;
        };
        if sets.sets.is_empty() {
            return;
        }
        let mut taken = mem::take(sets);
        for queued in &taken.sets {
            self.set_queued(&taken.texts, queued);
        }
        taken.sets.clear();
        taken.texts.clear();
        // Kept for its room.
        if let Some(sets) = self.ui_sets() {
            *sets = taken;
        }
    }

    /// Applies `queued`, whose text is in `texts`, to each UI it names.
    ///
    /// It warns once per UI and node of what it can't set.
    fn set_queued(&mut self, texts: &str, queued: &Queued) {
        let node = &*queued.node;
        let mut found = false;
        for at in 0..self.ui_parts().uis.count() {
            let ui = GameUi(u32::try_from(at).expect("fewer than 2³² UIs"));
            if !self.ui_parts().uis.is_named(ui, &queued.ui) {
                continue;
            }
            found = true;
            let set = match &queued.to {
                To::Text(span) => ui.set_text(self, node, &texts[span.clone()]),
                To::Visible(visible) => ui.set_visible(self, node, *visible),
                To::Disabled(disabled) => ui.set_disabled(self, node, *disabled),
                To::Number(number) => ui.set_number(self, node, *number),
                To::On(on) => ui.set_value(self, node, UiValue::On(*on)),
                To::Typed(span) => ui.set_typed(self, node, &texts[span.clone()]),
            };
            if let Err(error) = set {
                self.warn_once(queued, Some(&error));
            }
        }
        if !found {
            self.warn_once(queued, None);
        }
    }

    /// Warns of `error` setting `queued`, unless it warned of it already.
    ///
    /// With `None`, it warns that no UI has `queued`'s name.
    fn warn_once(&mut self, queued: &Queued, error: Option<&Error>) {
        let uis = &mut self.ui_parts().uis;
        let node = error.map(|_| Arc::clone(&queued.node));
        let key = (Arc::clone(&queued.ui), node);
        if uis.warned.contains(&key) {
            return;
        }
        let (ui, node) = (&*queued.ui, &*queued.node);
        match error {
            Some(error) => warn!(
                code = error.code(),
                ui, node, "A script's set of {node:?} of UI {ui:?} sets nothing: {error:#}"
            ),
            None => {
                let names = uis.names();
                warn!(
                    code = "ui.no_ui",
                    ui,
                    node,
                    "No UI was added as {ui:?}, so a script's set of {node:?} sets nothing: the \
                     UIs are {names:?}"
                );
            }
        }
        uis.warned.push(key);
    }
}

impl GameUi {
    /// Has the slider named `name` hold `number`, or the drop-down of that name choose its option
    /// `number`, from 0.
    ///
    /// Fails like [`set_value`](Self::set_value) does. Also fails with `ui.bad_value` for a
    /// drop-down's number that isn't a whole number from 0.
    fn set_number(self, cx: &mut Context, name: &str, number: f64) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "value", widgets::holds)?;
        let value = match state.nodes[found].widget {
            // Below 2^53, every whole number is exact and fits.
            Widget::Dropdown { .. } if (0.0..9.007_199_254_740_992e15).contains(&number) => {
                if number.fract() != 0.0 {
                    return Err(not_a_choice(&state.name, name, number));
                }
                UiValue::Choice(number as usize)
            }
            Widget::Dropdown { .. } => return Err(not_a_choice(&state.name, name, number)),
            _ => UiValue::Number(number as f32),
        };
        self.set_value(cx, name, value)
    }

    /// Has the text field named `name` hold `text`, like [`set_text`](Self::set_text) does.
    ///
    /// Fails like [`set_value`](Self::set_value) does for a text: `ui.bad_value` for a widget other
    /// than a text field.
    fn set_typed(self, cx: &mut Context, name: &str, text: &str) -> Result<()> {
        let state = cx.ui_parts().uis.state(self);
        let found = state.settable(name, "value", widgets::holds)?;
        if matches!(state.nodes[found].widget, Widget::Field { .. }) {
            return self.set_text(cx, name, text);
        }
        // Refused because the node isn't a text field. It allocates only to fail.
        self.set_value(cx, name, UiValue::Text(text.to_owned()))
    }
}

/// `ui.bad_value` for `number`, which drop-down `name` of UI `ui` can't choose.
fn not_a_choice(ui: &str, name: &str, number: f64) -> Error {
    let message = format!(
        "node `{name}` of UI `{ui}` is a drop-down, whose choice is a whole number from 0, not \
         {number}"
    );
    Error::new("ui.bad_value", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A HUD: a text, a button, and a widget of each kind.
    const HUD: &str = r#"(
    nodes: [
        Column(
            children: [
                Text(name: "gold", text: "GOLD"),
                Button(name: "start", text: "START"),
                Slider(name: "volume", step: 0.1, value: 0.5),
                Toggle(name: "sound", text: "SOUND"),
                Dropdown(name: "difficulty", options: ["EASY", "NORMAL", "HARD"], choice: 1),
                Field(name: "player", hint: "NAME", most: 8),
            ],
        ),
    ],
)"#;

    /// A context with the HUD added as `hud` twice, and the handles.
    fn hud(scratch: &str) -> (Context, [GameUi; 2], crate::dirs::tests::Scratch) {
        let scratch = crate::dirs::tests::Scratch::new(scratch);
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("hud.ui");
        std::fs::write(&path, HUD).expect("a UI");
        let mut cx = Context::seeded(0).root(scratch.0.clone());
        let uis = [(); 2].map(|()| cx.add_ui("hud", &path).expect("added"));
        (cx, uis, scratch)
    }

    /// What node `name` of `ui` says.
    fn says(cx: &mut Context, ui: GameUi, name: &str) -> String {
        let state = cx.ui_parts().uis.state(ui);
        let found = state.named(name).expect("a node");
        state.nodes[found].text.clone()
    }

    fn arc(text: &str) -> Arc<str> {
        Arc::from(text)
    }

    /// Sets queued in the world apply in order, once, to every UI added under the name, leaving
    /// the queue empty.
    #[test]
    fn sets_queued_in_the_world_apply_to_each_ui_so_named() {
        let (mut cx, uis, _scratch) = hud("ui-sets");
        let world = cx.world_mut();
        world.set_ui(arc("hud"), arc("gold"), UiSet::Text("GOLD 30"));
        world.set_ui(arc("hud"), arc("gold"), UiSet::Text("GOLD 25"));
        world.set_ui(arc("hud"), arc("start"), UiSet::Disabled(true));
        world.set_ui(arc("hud"), arc("sound"), UiSet::Visible(false));
        world.set_ui(arc("hud"), arc("volume"), UiSet::Number(0.8));
        world.set_ui(arc("hud"), arc("sound"), UiSet::On(true));
        world.set_ui(arc("hud"), arc("difficulty"), UiSet::Number(2.0));
        world.set_ui(arc("hud"), arc("player"), UiSet::Typed("ADA"));
        assert_eq!(cx.world().ui_sets().len(), 8);
        cx.set_queued_ui();
        assert!(cx.world().ui_sets().is_empty());
        for ui in uis {
            assert_eq!(says(&mut cx, ui, "gold"), "GOLD 25");
            let state = cx.ui_parts().uis.state(ui);
            let start = state.named("start").expect("a node");
            let sound = state.named("sound").expect("a node");
            assert!(state.nodes[start].disabled);
            assert!(!state.nodes[sound].visible);
            let values = ["volume", "sound", "difficulty", "player"]
                .map(|name| ui.value(&mut cx, name).expect("a widget"));
            let expected = [
                UiValue::Number(0.8),
                UiValue::On(true),
                UiValue::Choice(2),
                UiValue::Text("ADA".to_owned()),
            ];
            assert_eq!(values, expected);
        }
    }

    /// A set of a UI name no UI has, or a set its node refuses, sets nothing. The sets after it
    /// apply. Each warns once per UI and node, however often it's set.
    #[test]
    fn sets_that_fail_set_nothing_and_warn_once() {
        let (mut cx, [ui, _], _scratch) = hud("ui-sets-fail");
        for _ in 0..2 {
            let world = cx.world_mut();
            world.set_ui(arc("menu"), arc("gold"), UiSet::Text("GOLD 1"));
            world.set_ui(arc("hud"), arc("silver"), UiSet::Text("SILVER 1"));
            world.set_ui(arc("hud"), arc("gold"), UiSet::Number(1.0));
            world.set_ui(arc("hud"), arc("difficulty"), UiSet::Number(1.5));
            world.set_ui(arc("hud"), arc("difficulty"), UiSet::Number(3.0));
            world.set_ui(arc("hud"), arc("volume"), UiSet::Typed("LOUD"));
            world.set_ui(arc("hud"), arc("gold"), UiSet::Text("GOLD 2"));
            cx.set_queued_ui();
        }
        assert_eq!(says(&mut cx, ui, "gold"), "GOLD 2");
        let difficulty = ui.value(&mut cx, "difficulty").expect("a widget");
        assert_eq!(difficulty, UiValue::Choice(1));
        // The unknown UI, then each node that refused: `difficulty` once for both its refusals.
        let warned: Vec<(&str, Option<&str>)> = (cx.ui_parts().uis.warned.iter())
            .map(|(ui, node)| (&**ui, node.as_deref()))
            .collect();
        let expected = [
            ("menu", None),
            ("hud", Some("silver")),
            ("hud", Some("gold")),
            ("hud", Some("difficulty")),
            ("hud", Some("volume")),
        ];
        assert_eq!(warned, expected);
    }

    /// Each refusal keeps its setter's code.
    #[test]
    fn a_refused_set_keeps_its_code() {
        let (mut cx, [ui, _], _scratch) = hud("ui-sets-codes");
        let refusals = [
            (ui.set_number(&mut cx, "silver", 1.0), "ui.no_node"),
            (ui.set_number(&mut cx, "gold", 1.0), "ui.wrong_kind"),
            (ui.set_number(&mut cx, "difficulty", 1.5), "ui.bad_value"),
            (ui.set_number(&mut cx, "difficulty", -1.0), "ui.bad_value"),
            (ui.set_number(&mut cx, "difficulty", 3.0), "ui.bad_value"),
            (ui.set_number(&mut cx, "volume", f64::NAN), "ui.bad_value"),
            (ui.set_typed(&mut cx, "volume", "LOUD"), "ui.bad_value"),
        ];
        for (at, (refused, code)) in refusals.into_iter().enumerate() {
            let error = refused.expect_err("refused");
            assert_eq!(error.code(), code, "refusal {at}: {error:#}");
        }
    }
}
