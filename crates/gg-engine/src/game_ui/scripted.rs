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

use gg_core::math::Vec4;
use tracing::warn;

use super::{UiData, UiKey};
use crate::codes;
use crate::{Context, World};

/// What a world's ticks set of UIs ([`World::set_ui_for`](WorldUi::set_ui_for)), in order, and the
/// names scripts read for the run to check ([`World::read_ui`](WorldUi::read_ui),
/// [`World::read_action`](WorldUi::read_action)).
///
/// It is a resource, empty between ticks, so no snapshot holds one. No hash, recording or scene
/// reads it.
#[derive(Clone, Default)]
pub(crate) struct Sets {
    sets: Vec<Queued>,
    /// The lists' items, one list after another.
    items: Vec<Item>,
    /// The items' fields, one item after another.
    fields: Vec<(Span, Held)>,
    /// The sets' names and texts, one after another. It and the lists above are kept for their
    /// room.
    texts: String,
    /// Each UI's name and node's name read.
    nodes_read: Vec<(Arc<str>, Arc<str>)>,
    actions_read: Vec<Arc<str>>,
}

/// A text of [`Sets::texts`].
type Span = Range<usize>;

/// A set of the UIs a layer added as `ui`.
#[derive(Clone)]
struct Queued {
    ui: Span,
    to: To,
    /// The only player whose run applies it, if any ([`World::set_ui_for`](WorldUi::set_ui_for)).
    player: Option<u8>,
}

#[derive(Clone)]
enum To {
    /// A name of its data, and its value.
    Data(Span, Held),
    /// The list's name, and its items among [`Sets::items`].
    List(Span, Range<usize>),
    /// The node to move the focus to.
    Focus(Span),
    Show(bool),
}

#[derive(Clone)]
struct Item {
    key: HeldKey,
    /// Its fields among [`Sets::fields`].
    fields: Range<usize>,
}

#[derive(Clone)]
enum HeldKey {
    Number(u64),
    Name(Span),
}

/// A [`UiData`]. An image is named by text, as data takes it.
#[derive(Clone)]
enum Held {
    Number(f64),
    Flag(bool),
    Text(Span),
    Color(Vec4),
}

impl Held {
    fn data<'a>(&self, texts: &'a str) -> UiData<'a> {
        match self {
            Self::Number(number) => UiData::Number(*number),
            Self::Flag(flag) => UiData::Flag(*flag),
            Self::Text(text) => UiData::Text(&texts[text.clone()]),
            Self::Color(color) => UiData::Color(*color),
        }
    }
}

impl Sets {
    fn text(&mut self, text: &str) -> Span {
        let from = self.texts.len();
        self.texts.push_str(text);
        from..self.texts.len()
    }

    fn held(&mut self, value: UiData<'_>) -> Held {
        match value {
            UiData::Number(number) => Held::Number(number),
            UiData::Flag(flag) => Held::Flag(flag),
            UiData::Text(text) | UiData::Asset(text) => Held::Text(self.text(text)),
            UiData::Color(color) => Held::Color(color),
        }
    }

    /// The UI that `queued` sets, and what of it, for a warning: a name, a node, or nothing.
    fn named(&self, queued: &Queued) -> (&str, &str) {
        let what = match &queued.to {
            To::Data(name, _) | To::List(name, _) | To::Focus(name) => &self.texts[name.clone()],
            To::Show(_) => "",
        };
        (&self.texts[queued.ui.clone()], what)
    }

    /// The actions read and not yet checked. For tests.
    #[cfg(all(test, feature = "dev"))]
    pub(crate) fn actions_read(&self) -> &[Arc<str>] {
        &self.actions_read
    }

    /// Each set as its UI, the only player whose run applies it, if any, and what it sets. For
    /// tests.
    #[cfg(test)]
    fn written(&self) -> Vec<String> {
        let data = |value: &Held| format!("{:?}", value.data(&self.texts));
        let set = |queued: &Queued| {
            let (ui, what) = self.named(queued);
            let to = match &queued.to {
                To::Data(_, value) => format!(" {what} = {}", data(value)),
                To::List(_, items) => {
                    let item = |item: &Item| {
                        let key = match &item.key {
                            HeldKey::Number(number) => number.to_string(),
                            HeldKey::Name(name) => self.texts[name.clone()].to_owned(),
                        };
                        let fields = self.fields[item.fields.clone()].iter();
                        let fields = fields.map(|(name, value)| {
                            format!(" {} = {}", &self.texts[name.clone()], data(value))
                        });
                        // A table gives its fields in no order of their own.
                        let mut fields: Vec<String> = fields.collect();
                        fields.sort_unstable();
                        format!("{key}:{}", fields.join(","))
                    };
                    let items: Vec<String> = self.items[items.clone()].iter().map(item).collect();
                    format!(" {what} = [{}]", items.join("; "))
                }
                To::Focus(_) => format!(" focus {what}"),
                To::Show(shown) => format!(" show {shown}"),
            };
            let of = queued
                .player
                .map_or(String::new(), |player| format!(" of {player}"));
            format!("{ui}{of}:{to}")
        };
        self.sets.iter().map(set).collect()
    }
}

/// What a tick sets of the UIs of one name. [`queue`](Self::queue) has it set. Dropped before that,
/// it sets nothing, so a call that fails halfway sets nothing either.
pub(crate) struct UiSets<'a> {
    sets: &'a mut Sets,
    ui: Span,
    player: Option<u8>,
    /// How many sets, items, fields and bytes of text there were before, until it's queued.
    before: Option<[usize; 4]>,
}

impl UiSets<'_> {
    fn push(&mut self, to: To) {
        self.sets.sets.push(Queued {
            ui: self.ui.clone(),
            to,
            player: self.player,
        });
    }

    /// Sets a name of their data, like [`GameUi::set`](super::GameUi::set).
    pub(crate) fn data(&mut self, name: &str, value: UiData<'_>) {
        let (name, value) = (self.sets.text(name), self.sets.held(value));
        self.push(To::Data(name, value));
    }

    /// Moves their focus, like [`GameUi::focus`](super::GameUi::focus).
    pub(crate) fn focus(&mut self, node: &str) {
        let node = self.sets.text(node);
        self.push(To::Focus(node));
    }

    /// Shows or hides them, like [`GameUi::show`](super::GameUi::show).
    pub(crate) fn show(&mut self, shown: bool) {
        self.push(To::Show(shown));
    }

    /// Writes the list `name` whole, like [`GameUi::list`](super::GameUi::list), from the items
    /// given next.
    pub(crate) fn list(&mut self, name: &str) {
        let (name, end) = (self.sets.text(name), self.sets.items.len());
        self.push(To::List(name, end..end));
    }

    /// Adds an item to the list, after those given.
    pub(crate) fn item(&mut self, key: UiKey<'_>) {
        let key = match key {
            UiKey::Number(number) => HeldKey::Number(number),
            UiKey::Name(name) => HeldKey::Name(self.sets.text(name)),
        };
        let end = self.sets.fields.len();
        let fields = end..end;
        self.sets.items.push(Item { key, fields });
        if let Some(To::List(_, items)) = self.sets.sets.last_mut().map(|last| &mut last.to) {
            items.end = self.sets.items.len();
        }
    }

    /// Sets `field` of the item last added.
    pub(crate) fn field(&mut self, field: &str, value: UiData<'_>) {
        let set = (self.sets.text(field), self.sets.held(value));
        self.sets.fields.push(set);
        if let Some(item) = self.sets.items.last_mut() {
            item.fields.end = self.sets.fields.len();
        }
    }

    pub(crate) fn queue(mut self) {
        self.before = None;
    }
}

impl Drop for UiSets<'_> {
    fn drop(&mut self) {
        if let Some([sets, items, fields, texts]) = self.before {
            self.sets.sets.truncate(sets);
            self.sets.items.truncate(items);
            self.sets.fields.truncate(fields);
            self.sets.texts.truncate(texts);
        }
    }
}

/// What scripts' UIs add to [`World`]: sets of UIs a tick queues, and the names scripts read.
pub(crate) trait WorldUi {
    /// Starts sets of every UI a layer added as `ui` ([`Context::add_ui`]), for
    /// [`UiSets::queue`] to queue.
    ///
    /// They apply once the tick has run. What a UI shows never feeds the world, as the module doc
    /// says. A name no UI has sets nothing, and warns `ui.no_ui` once as the set applies. A name or
    /// a node that the UI's file doesn't have sets nothing either, and warns with gg-ui's codes.
    /// Once the queue has held as many sets and as much text, it allocates nothing.
    ///
    /// Given `player`, only that player's run applies them, a run outside a session being player
    /// 0's. So each player's run can show its own player's state, such as a HUD of that player's
    /// health, while every run ticks alike.
    fn set_ui_for(&mut self, player: Option<u8>, ui: &str) -> UiSets<'_>;

    /// Queues node `node` of the UIs added as `ui`, which a script read (`gg.ui.pressed`,
    /// `gg.ui.pressed_item`, `gg.ui.changed`), for the run to check once the tick has run.
    ///
    /// A run with UIs warns once per UI and node of a name none has (`ui.no_ui`, `ui.no_node`). A
    /// run without UIs, such as a replay, checks nothing.
    fn read_ui(&mut self, ui: Arc<str>, node: Arc<str>);

    /// Queues action `action`, which a script read (`gg.action`'s calls), for the run to check
    /// once the tick has run, like `luau::Known` says.
    fn read_action(&mut self, action: Arc<str>);

    /// The UI sets queued and not yet applied, as [`Sets::written`] writes them. For tests.
    #[cfg(test)]
    fn ui_sets(&self) -> Vec<String>;
}

impl WorldUi for World {
    fn set_ui_for(&mut self, player: Option<u8>, ui: &str) -> UiSets<'_> {
        let sets = sets(self);
        let before = [
            sets.sets.len(),
            sets.items.len(),
            sets.fields.len(),
            sets.texts.len(),
        ];
        UiSets {
            ui: sets.text(ui),
            sets,
            player,
            before: Some(before),
        }
    }

    fn read_ui(&mut self, ui: Arc<str>, node: Arc<str>) {
        sets(self).nodes_read.push((ui, node));
    }

    fn read_action(&mut self, action: Arc<str>) {
        sets(self).actions_read.push(action);
    }

    #[cfg(test)]
    fn ui_sets(&self) -> Vec<String> {
        self.resource::<Sets>().map_or(Vec::new(), Sets::written)
    }
}

/// The queue of sets and names read, made if `world` has none.
fn sets(world: &mut World) -> &mut Sets {
    if world.resource::<Sets>().is_none() {
        world.insert_resource(Sets::default());
    }
    world.resource_mut::<Sets>().expect("inserted")
}

impl Context {
    /// Applies what the world's ticks set of UIs ([`World::set_ui_for`](WorldUi::set_ui_for)), in
    /// order, and empties the queue.
    ///
    /// Allocates nothing that setting the same through [`GameUi`](super::GameUi) wouldn't.
    ///
    /// It also checks the names scripts read ([`World::read_ui`](WorldUi::read_ui),
    /// [`World::read_action`](WorldUi::read_action)).
    pub(crate) fn set_queued_ui(&mut self) {
        let Some(sets) = self.ui_sets() else {
            return;
        };
        if sets.sets.is_empty() && sets.nodes_read.is_empty() && sets.actions_read.is_empty() {
            return;
        }
        let mut taken = mem::take(sets);
        for queued in &taken.sets {
            self.set_queued(&taken, queued);
        }
        for (ui, node) in &taken.nodes_read {
            self.check_read(ui, node);
        }
        #[cfg(feature = "dev")]
        self.dev.actions.read(&mut taken.actions_read);
        taken.sets.clear();
        taken.items.clear();
        taken.fields.clear();
        taken.texts.clear();
        taken.nodes_read.clear();
        taken.actions_read.clear();
        // Kept for its room.
        if let Some(sets) = self.ui_sets() {
            *sets = taken;
        }
    }

    /// Applies `queued`, one of `sets`, to each UI it names.
    ///
    /// It warns once per UI name no UI has, and once per node that can't have the focus. gg-ui
    /// warns of the rest, as the frame that draws the UI ends.
    fn set_queued(&mut self, sets: &Sets, queued: &Queued) {
        let uis = &mut *self.ui_parts().uis;
        let ((ui, what), player) = (sets.named(queued), queued.player);
        if !uis.has(ui) {
            return self.warn_no_ui(ui, what);
        }
        match &queued.to {
            To::Data(_, value) => uis.set(ui, player, what, value.data(&sets.texts)),
            To::List(_, items) => {
                for mut list in uis.list_writer(ui, player, what) {
                    for item in &sets.items[items.clone()] {
                        let key = match &item.key {
                            HeldKey::Number(number) => UiKey::Number(*number),
                            HeldKey::Name(name) => UiKey::Name(&sets.texts[name.clone()]),
                        };
                        let fields = sets.fields[item.fields.clone()].iter();
                        fields.fold(list.item(key), |item, (field, value)| {
                            item.set(&sets.texts[field.clone()], value.data(&sets.texts))
                        });
                    }
                }
            }
            To::Show(shown) => uis.show(ui, player, *shown),
            To::Focus(_) => {
                for error in uis.focus(ui, player, what) {
                    let known = |(of, node): &(Arc<str>, Option<Arc<str>>)| {
                        **of == *ui && node.as_deref() == Some(what)
                    };
                    if !uis.warned.iter().any(known) && uis.warned.len() < MOST_WARNED {
                        gg_core::log_warn!(error, ui, node = what, "{error:#}");
                        uis.warned.push((ui.into(), Some(what.into())));
                    }
                }
            }
        }
    }

    /// Warns once if no UI named `ui` has a node named `node`, which a script read.
    ///
    /// A run without UIs checks nothing, because it may be one that shows none, such as a replay.
    fn check_read(&mut self, ui: &Arc<str>, node: &Arc<str>) {
        let uis = &mut *self.ui_parts().uis;
        let named = uis.has(ui);
        if uis.names().is_empty() || named && uis.has_node(ui, node) {
            return;
        }
        let key = (Arc::clone(ui), named.then(|| Arc::clone(node)));
        if uis.warned.contains(&key) || uis.warned.len() >= MOST_WARNED {
            return;
        }
        let (ui, node) = (&**ui, &**node);
        if named {
            warn!(
                code = gg_ui::codes::UI_NO_NODE.as_str(),
                ui,
                node,
                "A script reads node {node:?} of UI {ui:?}, which has no node of that name, so \
                 it reads nil"
            );
        } else {
            let names = uis.names();
            warn!(
                code = codes::UI_NO_UI.as_str(),
                ui,
                node,
                "A script reads node {node:?} of UI {ui:?}, but no UI was added as {ui:?}, so it \
                 reads nil: the UIs are {names:?}"
            );
        }
        uis.warned.push(key);
    }

    /// Warns that no UI has the name `ui`, which a script set `what` of, unless it warned of that
    /// name already.
    fn warn_no_ui(&mut self, ui: &str, what: &str) {
        let uis = &mut *self.ui_parts().uis;
        if (uis.warned.iter()).any(|(known, node)| **known == *ui && node.is_none())
            || uis.warned.len() >= MOST_WARNED
        {
            return;
        }
        let names = uis.names();
        warn!(
            code = codes::UI_NO_UI.as_str(),
            ui,
            name = what,
            "No UI was added as {ui:?}, so what a script sets of it sets nothing: the UIs are \
             {names:?}"
        );
        uis.warned.push((ui.into(), None));
    }
}

/// The most missing UI and node names [`Uis::warned`](super::uis::Uis) remembers.
const MOST_WARNED: usize = 256;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GameUi;

    /// A HUD: texts, two buttons, one that an `if` makes, and a list's.
    const HUD: &str = "
        data {
            gold: 0; over: false; title: \"A\"; tint: #ffffff
            slots: [ { key: 1, label: \"one\", count: 1 } ]
        }
        focus: start
        column {
            text gold \"GOLD {gold}\"
            text title \"{title}\" { text.color: {tint} }
            button start \"START\"
            button stop \"STOP\"
            if over { button again \"AGAIN\" }
            for slot in slots { button slot \"{slot.label} {slot.count}\" }
        }
    ";

    /// A context with the HUD added as `hud` twice, and the handles.
    fn hud(scratch: &str) -> (Context, [GameUi; 2], crate::dirs::tests::Scratch) {
        let scratch = crate::dirs::tests::Scratch::new(scratch);
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("hud.ui");
        std::fs::write(&path, HUD).expect("a UI");
        let mut cx = Context::seeded(0).root(scratch.0.clone());
        let uis = [(); 2].map(|()| cx.add_ui("hud", &path).expect("added"));
        for ui in uis {
            ui.draw(&mut cx);
        }
        (cx, uis, scratch)
    }

    fn arc(text: &str) -> Arc<str> {
        Arc::from(text)
    }

    fn ui_codes(logged: &crate::testing::Logged) -> Vec<String> {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code.starts_with("ui.")).collect()
    }

    /// Queues what `sets` sets of the UIs named `hud`.
    fn queue(cx: &mut Context, player: Option<u8>, sets: impl FnOnce(&mut UiSets<'_>)) {
        let mut queued = cx.world_mut().set_ui_for(player, "hud");
        sets(&mut queued);
        queued.queue();
    }

    /// Draws `uis` in a frame, and gives what the last says.
    fn drawn(cx: &mut Context, uis: [GameUi; 2]) -> String {
        for ui in uis {
            ui.draw(cx);
        }
        let uis = &mut *cx.ui_parts().uis;
        uis.handed_off();
        uis.paint.text.clone()
    }

    /// What ticks set applies in order once they have run, to every UI of the name. A tick that
    /// runs again, like rollback's, sets it again, and the UIs show what the latest set.
    #[test]
    fn what_ticks_set_shows_in_each_ui_so_named() {
        let logged = crate::testing::logged();
        let (mut cx, uis, _scratch) = hud("ui-sets");
        for gold in [3.0, 12.0] {
            queue(&mut cx, None, |sets| {
                sets.data("gold", gold.into());
                sets.data("title", "Zoë".into());
                sets.data("tint", Vec4::new(1.0, 0.5, 0.0, 1.0).into());
                sets.list("slots");
                for (key, label) in [(UiKey::Number(7), "sword"), (UiKey::Number(2), "rope")] {
                    sets.item(key);
                    sets.field("label", label.into());
                }
                sets.field("count", 9.into());
                sets.data("over", true.into());
            });
            cx.set_queued_ui();
            assert!(cx.world().ui_sets().is_empty(), "taken");
        }
        let says = drawn(&mut cx, uis);
        assert_eq!(says, "GOLD 12ZoëSTARTSTOPAGAINSWORD 1ROPE 9");
        assert!(uis[0].rect(&mut cx, "slot:7").is_some());
        // Hidden, each leaves, and shown, it's there with its data.
        queue(&mut cx, None, |sets| sets.show(false));
        cx.set_queued_ui();
        assert_eq!(drawn(&mut cx, uis), says, "what's drawn last, gone by now");
        assert!(uis.iter().all(|ui| !ui.showing(&mut cx)));
        queue(&mut cx, None, |sets| sets.show(true));
        cx.set_queued_ui();
        assert_eq!(drawn(&mut cx, uis), says);
        assert!(uis.iter().all(|ui| ui.showing(&mut cx)));
        // An empty list has no items.
        queue(&mut cx, None, |sets| sets.list("slots"));
        cx.set_queued_ui();
        assert_eq!(drawn(&mut cx, uis), "GOLD 12ZoëSTARTSTOPAGAIN");
        assert!(ui_codes(&logged).is_empty(), "nothing to warn of");
    }

    /// Only the player's own run applies what's set for one. A run outside a session is player 0's.
    #[test]
    fn a_set_for_one_player_applies_on_that_run_alone() {
        let (mut cx, uis, _scratch) = hud("ui-sets-player");
        for player in [0, 1] {
            queue(&mut cx, Some(player), |sets| {
                sets.data("gold", (player + 5).into());
                sets.list("slots");
                sets.focus(if player == 0 { "stop" } else { "start" });
            });
        }
        queue(&mut cx, Some(1), |sets| sets.show(false));
        cx.set_queued_ui();
        assert_eq!(drawn(&mut cx, uis), "GOLD 5ASTARTSTOP");
        for ui in uis {
            assert_eq!(ui.focused(&mut cx).as_deref(), Some("stop"));
            assert!(ui.showing(&mut cx));
        }
    }

    /// Once the queue has held as much, setting the same names and keys each tick allocates
    /// nothing, whatever the values.
    #[test]
    fn ticks_that_set_the_same_names_allocate_nothing() {
        let (mut cx, uis, _scratch) = hud("ui-sets-allocations");
        let mut tick = |gold: u32| {
            let (allocated, ()) = crate::allocations::counted(|| {
                queue(&mut cx, None, |sets| {
                    sets.data("gold", gold.into());
                    sets.data("title", ["even", "odd"][gold as usize % 2].into());
                    sets.list("slots");
                    for key in 0..4 {
                        sets.item(UiKey::Number(key));
                        sets.field("count", (gold + 1).into());
                    }
                    sets.focus("start");
                });
                cx.set_queued_ui();
            });
            drawn(&mut cx, uis);
            allocated
        };
        let _warm: u64 = (0..3).map(&mut tick).sum();
        assert_eq!((3..9).map(tick).sum::<u64>(), 0);
    }

    /// A tick that opens an `if` branch and immediately calls `focus` on a button inside that
    /// branch focuses the button on the next draw without errors or warnings.
    #[test]
    fn same_tick_branch_open_and_focus_applies_on_next_draw() {
        let (mut cx, uis, _scratch) = hud("ui-sets-same-tick-focus");
        let logged = crate::testing::logged();
        queue(&mut cx, None, |sets| {
            sets.data("over", true.into());
            sets.focus("again");
        });
        cx.set_queued_ui();
        let _ = drawn(&mut cx, uis);
        for ui in uis {
            assert_eq!(ui.focused(&mut cx).as_deref(), Some("again"));
        }
        assert!(ui_codes(&logged).is_empty(), "no warning expected");
    }

    /// A replay's tick applies what it set of the UIs and empties the queue, as a run's tick does.
    #[test]
    fn a_replays_ticks_apply_what_they_set_as_a_runs_do() {
        struct Gilder;

        impl crate::Layer for Gilder {
            fn ticks(&mut self) -> Option<crate::Ticks> {
                Some(crate::Ticks::each(|world, tick| {
                    let mut sets = world.set_ui_for(None, "hud");
                    sets.data("gold", (tick.number as f64).into());
                    sets.queue();
                }))
            }
        }

        let mut shown = Vec::new();
        for replayed in [false, true] {
            let (mut cx, uis, _scratch) =
                hud(["ui-sets-run", "ui-sets-replay"][usize::from(replayed)]);
            let mut stack = crate::layer::Stack::default();
            stack.push_layer(Gilder);
            stack.attach(&mut cx).expect("loaded");
            for number in 0..3 {
                let tick = crate::Tick { number };
                if replayed {
                    stack
                        .replay_tick(&mut cx, tick, |_, _, _| Ok(()))
                        .expect("replayed");
                } else {
                    assert!(stack.tick(&mut cx, tick));
                }
                assert!(
                    cx.world().ui_sets().is_empty(),
                    "replayed {replayed}, tick {number}"
                );
            }
            shown.push(drawn(&mut cx, uis));
        }
        assert!(shown[0].starts_with("GOLD 2"), "{shown:?}");
        assert_eq!(shown[0], shown[1]);
    }

    /// Sets that fail halfway are dropped, and set nothing. Those before them stay.
    #[test]
    fn sets_never_queued_set_nothing() {
        let (mut cx, _, _scratch) = hud("ui-sets-dropped");
        queue(&mut cx, None, |sets| sets.data("gold", 1.into()));
        let mut dropped = cx.world_mut().set_ui_for(None, "hud");
        dropped.data("gold", 2.into());
        dropped.list("slots");
        dropped.item(UiKey::Name("a"));
        dropped.field("label", "b".into());
        drop(dropped);
        assert_eq!(cx.world().ui_sets(), ["hud: gold = Number(1.0)"]);
        let sets = cx.ui_sets().expect("queued");
        assert_eq!((sets.items.len(), sets.fields.len()), (0, 0));
        assert_eq!(sets.texts, "hudgold");
    }

    /// A UI, a name of its data or a node that isn't there warns once, and so does a value of
    /// another type.
    #[test]
    fn what_a_ui_can_t_take_warns_once() {
        let logged = crate::testing::logged();
        let (mut cx, uis, _scratch) = hud("ui-sets-refused");
        for _ in 0..2 {
            let mut other = cx.world_mut().set_ui_for(None, "menu");
            other.data("gold", 3.into());
            other.show(true);
            other.queue();
            queue(&mut cx, None, |sets| {
                sets.focus("gold");
                sets.focus("stopp");
                sets.data("glod", 3.into());
                sets.data("title", 3.into());
            });
            cx.set_queued_ui();
            drawn(&mut cx, uis);
        }
        // gg-ui warns for each of the two UIs.
        let want = [
            "ui.no_ui",
            "ui.wrong_kind",
            "ui.no_node",
            "ui.unbound",
            "ui.wrong_type",
            "ui.unbound",
            "ui.wrong_type",
        ];
        assert_eq!(ui_codes(&logged), want);
    }

    /// A UI or node a script read that no UI has warns once, as the tick's sets apply. One that an
    /// `if` may make doesn't. A run without UIs, such as a replay, checks none.
    #[test]
    fn names_scripts_read_that_no_ui_has_warn_once() {
        let logged = crate::testing::logged();
        let (mut cx, _, _scratch) = hud("ui-reads");
        for _ in 0..2 {
            let world = cx.world_mut();
            world.read_ui(arc("hud"), arc("start"));
            world.read_ui(arc("hud"), arc("again"));
            world.read_ui(arc("hud"), arc("restart"));
            world.read_ui(arc("menu"), arc("play"));
            cx.set_queued_ui();
        }
        assert_eq!(ui_codes(&logged), ["ui.no_node", "ui.no_ui"]);
        let mut bare = Context::seeded(0);
        bare.world_mut().read_ui(arc("menu"), arc("play"));
        bare.set_queued_ui();
        assert!(ui_codes(&logged).is_empty(), "no UIs, no check");
        let sets = bare.ui_sets().expect("queued");
        assert!(sets.nodes_read.is_empty(), "taken");
    }

    /// Missing dynamic UI and node names cap `Uis.warned` at [`MOST_WARNED`].
    #[test]
    fn missing_dynamic_names_stay_capped() {
        let _logged = crate::testing::logged();
        let (mut cx, _, _scratch) = hud("ui-warned-cap");
        for i in 0..MOST_WARNED + 64 {
            let node = format!("missing_{i}");
            queue(&mut cx, None, |sets| sets.focus(&node));
            let mut missing_ui = cx.world_mut().set_ui_for(None, &format!("ui_{i}"));
            missing_ui.show(true);
            missing_ui.queue();
            cx.world_mut().read_ui(arc("hud"), arc(&node));
            cx.set_queued_ui();
        }
        assert_eq!(cx.ui_parts().uis.warned.len(), MOST_WARNED);
    }
}
