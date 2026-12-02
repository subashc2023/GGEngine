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

use gg_core::math::{Vec2, Vec4};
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
    /// How far it's moved, like [`GameUi::set_offset`] moves it.
    Offset(Vec2),
    /// What a panel or image keeps of its size, like [`GameUi::set_fill`] cuts it.
    Fill(Vec2),
    /// How many of a text's characters show, like [`GameUi::set_reveal`] sets it.
    Reveal(Option<u32>),
    /// Its color, like [`GameUi::set_color`] sets it.
    Color(Vec4),
    /// The texture a panel or image shows, by asset ID or path, like [`GameUi::set_image`] sets it.
    Image(&'a str),
    /// The focus, moved to the node like [`GameUi::set_focus`] moves it.
    Focus,
}

/// What a world's ticks set of UIs ([`World::set_ui_for`]), in order, and the names scripts read
/// for the run to check ([`World::read_ui`], [`World::read_action`]).
///
/// It is a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it.
#[derive(Clone, Default)]
pub(crate) struct Sets {
    sets: Vec<Queued>,
    /// The sets' texts, one after another, kept for their room.
    texts: String,
    /// Each UI's name and node's name read.
    nodes_read: Vec<(Arc<str>, Arc<str>)>,
    actions_read: Vec<Arc<str>>,
}

impl Sets {
    /// The actions read and not yet checked. For tests.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn actions_read(&self) -> &[Arc<str>] {
        &self.actions_read
    }
}

/// A set of node `node` of the UIs a layer added as `ui`.
///
/// Each name is shared with the VM that queued the set, so a set allocates nothing for its names.
#[derive(Clone, Debug, PartialEq)]
struct Queued {
    ui: Arc<str>,
    node: Arc<str>,
    to: To,
    /// The only player whose run applies it, if any ([`World::set_ui_for`]).
    player: Option<u8>,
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
    Offset(Vec2),
    Fill(Vec2),
    Reveal(Option<u32>),
    Color(Vec4),
    Image(Range<usize>),
    Focus,
}

impl World {
    /// Queues `set` like [`set_ui_for`](Self::set_ui_for), for every run. For tests.
    #[cfg(test)]
    pub(crate) fn set_ui(&mut self, ui: Arc<str>, node: Arc<str>, set: UiSet<'_>) {
        self.set_ui_for(None, ui, node, set);
    }

    /// Queues `set` of node `node` of every UI a layer added as `ui` ([`Context::add_ui`]).
    ///
    /// The set applies once the tick has run, like scripts' sets do. What a UI shows never feeds
    /// the world, as the module doc says. A name no UI has, or a node that refuses the set, sets
    /// nothing. It warns once as the set applies: per UI name for `ui.no_ui`, and per node and
    /// code for [`GameUi`]'s refusals. Once the queue has held as many sets and as much text, it
    /// allocates nothing.
    ///
    /// Given `player`, only that player's run applies it, a run outside a session being player
    /// 0's. So each player's run can show its own player's state, such as a HUD of that player's
    /// health, while every run ticks alike.
    pub(crate) fn set_ui_for(
        &mut self,
        player: Option<u8>,
        ui: Arc<str>,
        node: Arc<str>,
        set: UiSet<'_>,
    ) {
        let sets = self.sets();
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
            UiSet::Offset(offset) => To::Offset(offset),
            UiSet::Fill(fill) => To::Fill(fill),
            UiSet::Reveal(characters) => To::Reveal(characters),
            UiSet::Color(color) => To::Color(color),
            UiSet::Image(texture) => To::Image(keep(texture)),
            UiSet::Focus => To::Focus,
        };
        sets.sets.push(Queued {
            ui,
            node,
            to,
            player,
        });
    }

    /// The queue of sets and names read, made if the world has none.
    fn sets(&mut self) -> &mut Sets {
        if self.resource::<Sets>().is_none() {
            self.insert_resource(Sets::default());
        }
        self.resource_mut::<Sets>().expect("inserted")
    }

    /// Queues node `node` of the UIs added as `ui`, which a script read (`gg.ui.pressed`,
    /// `gg.ui.changed`), for the run to check once the tick has run.
    ///
    /// A run with UIs warns once per UI and node of a name none has (`ui.no_ui`, `ui.no_node`). A
    /// run without UIs, such as a replay, checks nothing.
    pub(crate) fn read_ui(&mut self, ui: Arc<str>, node: Arc<str>) {
        self.sets().nodes_read.push((ui, node));
    }

    /// Queues action `action`, which a script read (`gg.action`'s calls), for the run to check
    /// once the tick has run, like `luau::Known` says.
    pub(crate) fn read_action(&mut self, action: Arc<str>) {
        self.sets().actions_read.push(action);
    }

    /// The player whose run alone applies each UI set queued, if any. For tests.
    #[cfg(test)]
    pub(crate) fn ui_sets_players(&self) -> Vec<Option<u8>> {
        let sets = self.resource::<Sets>().map_or(&[][..], |sets| &sets.sets);
        sets.iter().map(|queued| queued.player).collect()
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
            To::Offset(offset) => UiSet::Offset(*offset),
            To::Fill(fill) => UiSet::Fill(*fill),
            To::Reveal(characters) => UiSet::Reveal(*characters),
            To::Color(color) => UiSet::Color(*color),
            To::Image(span) => UiSet::Image(&texts[span.clone()]),
            To::Focus => UiSet::Focus,
        };
        let sets = sets.sets.iter();
        sets.map(|queued| (&*queued.ui, &*queued.node, set(&queued.to)))
            .collect()
    }
}

impl Context {
    /// Applies what the world's ticks set of UIs ([`World::set_ui_for`]), in order, and empties the
    /// queue.
    ///
    /// Allocates nothing that setting the same through [`GameUi`] wouldn't.
    ///
    /// It also checks the names scripts read ([`World::read_ui`], [`World::read_action`]).
    pub(crate) fn set_queued_ui(&mut self) {
        let Some(sets) = self.ui_sets() else {
            return;
        };
        if sets.sets.is_empty() && sets.nodes_read.is_empty() && sets.actions_read.is_empty() {
            return;
        }
        let mut taken = mem::take(sets);
        let run = self.player().unwrap_or(0);
        for queued in &taken.sets {
            if queued.player.is_none_or(|player| player == run) {
                self.set_queued(&taken.texts, queued);
            }
        }
        for (ui, node) in &taken.nodes_read {
            self.check_read(ui, node);
        }
        #[cfg(feature = "dev")]
        self.dev.actions.read(&mut taken.actions_read);
        taken.sets.clear();
        taken.texts.clear();
        taken.nodes_read.clear();
        taken.actions_read.clear();
        // Kept for its room.
        if let Some(sets) = self.ui_sets() {
            *sets = taken;
        }
    }

    /// Applies `queued`, whose text is in `texts`, to each UI it names.
    ///
    /// It warns once per UI name no UI has. Each UI warns of its own refusals, once per node and
    /// code ([`GameUi`]'s setters).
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
                To::Offset(offset) => ui.set_offset(self, node, *offset),
                To::Fill(fill) => ui.set_fill(self, node, *fill),
                To::Reveal(characters) => ui.set_reveal(self, node, *characters),
                To::Color(color) => ui.set_color(self, node, *color),
                To::Image(span) => ui.set_image(self, node, &texts[span.clone()]),
                To::Focus => ui.set_focus(self, node),
            };
            // The UI warned of a refusal already.
            drop(set);
        }
        if !found {
            self.warn_no_ui(queued);
        }
    }

    /// Warns once if no UI named `ui` has a node named `node`, which a script read.
    ///
    /// A run without UIs checks nothing, because it may be one that shows none, such as a replay.
    fn check_read(&mut self, ui: &Arc<str>, node: &Arc<str>) {
        let uis = &mut self.ui_parts().uis;
        if uis.count() == 0 {
            return;
        }
        let (mut named, mut has) = (false, false);
        for at in 0..uis.count() {
            let game_ui = GameUi(u32::try_from(at).expect("fewer than 2³² UIs"));
            if uis.is_named(game_ui, ui) {
                named = true;
                has |= uis.state(game_ui).named(node).is_some();
            }
        }
        if has {
            return;
        }
        let key = (Arc::clone(ui), named.then(|| Arc::clone(node)));
        if uis.warned.contains(&key) {
            return;
        }
        let (ui, node) = (&**ui, &**node);
        if named {
            warn!(
                code = "ui.no_node",
                ui,
                node,
                "A script reads node {node:?} of UI {ui:?}, which has no node of that name, so \
                 it reads nil"
            );
        } else {
            let names = uis.names();
            warn!(
                code = "ui.no_ui",
                ui,
                node,
                "A script reads node {node:?} of UI {ui:?}, but no UI was added as {ui:?}, so it \
                 reads nil: the UIs are {names:?}"
            );
        }
        uis.warned.push(key);
    }

    /// Warns that no UI has `queued`'s name, unless it warned of that name already.
    fn warn_no_ui(&mut self, queued: &Queued) {
        let uis = &mut self.ui_parts().uis;
        let key = (Arc::clone(&queued.ui), None);
        if uis.warned.contains(&key) {
            return;
        }
        let (ui, node) = (&*queued.ui, &*queued.node);
        let names = uis.names();
        warn!(
            code = "ui.no_ui",
            ui,
            node,
            "No UI was added as {ui:?}, so a script's set of {node:?} sets nothing: the UIs are \
             {names:?}"
        );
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
                    let error = not_a_choice(&state.name, name, number);
                    return Err(state.refused(name, error));
                }
                UiValue::Choice(number as usize)
            }
            Widget::Dropdown { .. } => {
                let error = not_a_choice(&state.name, name, number);
                return Err(state.refused(name, error));
            }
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
                Panel(name: "bar", width: Fixed(100.0), height: Fixed(10.0)),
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

    /// A set for one player applies only on that player's run; a run outside a session is
    /// player 0's.
    #[test]
    fn a_set_for_a_player_applies_on_that_players_run() {
        let (mut cx, uis, _scratch) = hud("ui-sets-player");
        let world = cx.world_mut();
        world.set_ui_for(Some(0), arc("hud"), arc("gold"), UiSet::Text("GOLD 3"));
        world.set_ui_for(Some(1), arc("hud"), arc("gold"), UiSet::Text("GOLD 9"));
        cx.set_queued_ui();
        for ui in uis {
            assert_eq!(says(&mut cx, ui, "gold"), "GOLD 3");
        }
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
        let logged = crate::testing::logged();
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
        // Each UI of the name warns of each node's refusal once per code, and the unknown UI once:
        // `difficulty` once for both its refusals.
        let codes = logged
            .codes
            .try_iter()
            .filter(|code| code.starts_with("ui."));
        let codes: Vec<String> = codes.collect();
        let codes: Vec<&str> = codes.iter().map(String::as_str).collect();
        let refusals = [
            "ui.no_node",
            "ui.wrong_kind",
            "ui.bad_value",
            "ui.bad_value",
        ];
        let expected: Vec<&str> = (["ui.no_ui"].into_iter())
            .chain(refusals)
            .chain(refusals)
            .collect();
        let (mut codes, mut expected) = (codes, expected);
        codes.sort_unstable();
        expected.sort_unstable();
        assert_eq!(codes, expected);
        let warned = &cx.ui_parts().uis.warned;
        assert_eq!(*warned, [(arc("menu"), None)]);
    }

    /// A script's offset, fill, color and texture apply like [`GameUi`]'s setters do. A texture
    /// that doesn't load sets nothing.
    #[test]
    fn looks_queued_in_the_world_apply_to_each_ui_so_named() {
        let (mut cx, uis, scratch) = hud("ui-sets-looks");
        let pixels = [255; 8];
        let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
        let png = crate::image::tests::png(color, depth, 2, &pixels, None);
        std::fs::write(scratch.0.join("stripe.png"), png).expect("written");
        let red = Vec4::new(1.0, 0.0, 0.0, 1.0);
        let world = cx.world_mut();
        world.set_ui(arc("hud"), arc("bar"), UiSet::Offset(Vec2::new(5.0, -5.0)));
        world.set_ui(arc("hud"), arc("bar"), UiSet::Fill(Vec2::new(0.5, 1.0)));
        world.set_ui(arc("hud"), arc("gold"), UiSet::Color(red));
        world.set_ui(arc("hud"), arc("bar"), UiSet::Image("missing.png"));
        world.set_ui(arc("hud"), arc("bar"), UiSet::Image("stripe.png"));
        cx.set_queued_ui();
        for ui in uis {
            let state = cx.ui_parts().uis.state(ui);
            let [bar, gold] = ["bar", "gold"].map(|name| state.named(name).expect("a node"));
            assert_eq!(state.nodes[bar].offset, Vec2::new(5.0, -5.0));
            assert_eq!(state.set[bar].fill, Some(Vec2::new(0.5, 1.0)));
            assert_eq!(state.nodes[gold].looks[0].text, red);
            let shown = state.nodes[bar].looks[0]
                .texture
                .as_ref()
                .expect("a texture");
            assert_eq!((&*shown.name, shown.handle.is_some()), ("stripe.png", true));
        }
    }

    /// A UI or node a script read that no UI has warns once, as the tick's sets apply. A run
    /// without UIs, such as a replay, checks none.
    #[test]
    fn names_scripts_read_that_no_ui_has_warn_once() {
        let logged = crate::testing::logged();
        let (mut cx, _, _scratch) = hud("ui-reads");
        for _ in 0..2 {
            let world = cx.world_mut();
            world.read_ui(arc("hud"), arc("start"));
            world.read_ui(arc("hud"), arc("restart"));
            world.read_ui(arc("menu"), arc("play"));
            cx.set_queued_ui();
        }
        let ui_codes = || {
            let codes = logged.codes.try_iter();
            codes
                .filter(|code| code.starts_with("ui."))
                .collect::<Vec<_>>()
        };
        assert_eq!(ui_codes(), ["ui.no_node", "ui.no_ui"]);
        let mut bare = Context::seeded(0);
        bare.world_mut().read_ui(arc("menu"), arc("play"));
        bare.set_queued_ui();
        assert!(ui_codes().is_empty(), "no UIs, no check");
        let sets = bare.ui_sets().expect("queued");
        assert!(sets.nodes_read.is_empty(), "taken");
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
