//! The inspector: the Entities and Inspector panels.
//!
//! The Entities panel lists the world's entities as the tree of its hierarchy. It creates,
//! duplicates and deletes them. The Inspector panel shows the picked entity's components, edits
//! their fields, and adds and removes them.
//!
//! The inspector reaches the world only through its by-name calls, IDs and hierarchy, like the tool
//! API will. So an editor can show it for a game in another process. It names entities by their
//! names, where they have one, and their IDs. Its edits and operations are an author's, like a tool
//! API client's. The run applies them between ticks.
//!
//! Its link lets another layer pick and edit like the panels do. A remote Inspector shows a game's
//! world in another process through the tool API, and edits it through the API. Only development
//! builds have the UI (`dev`): a build without it has `none.rs` in its place.

mod commands;
mod entities;
mod fields;
mod inspected;
mod link;
mod placed;
mod presets;
mod remote;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::mem;
use std::rc::Rc;
use std::time::Duration;

use egui::{KeyboardShortcut, Modifiers};

use commands::Command;
use entities::{EntitiesView, FindRequest};
use fields::{Fields, Slot};
use inspected::{Inspected, Pending, Reverting};
pub use link::{InspectorLink, Play};
use link::{Linked, Linking, Picking, links_field};
pub use placed::Placement;
use presets::Preset;
use remote::Remote;

use gg_core::Result;

use crate::ecs::{Log, Operation};
use crate::edits::{self, Authored, Done};
use crate::math::DVec3;
use crate::reflect::{Meta, Shape, Type, Value};
use crate::{Context, DevUi, EntityId, Layer, Name, Reflect, World};

/// The Entities and Inspector panels.
///
/// An app adds them as an overlay, `.overlay(gg_engine::Inspector::default())`.
///
/// # Entities
///
/// The tree of the world's hierarchy.
///
/// - A row's arrow shows or hides its children. Collapse All hides them all. A list of the
///   entities with one component can replace the tree.
/// - Find takes an ID pasted from a scene or log, or part of a name. The magnifier opens it over
///   the header. Each Enter goes to the next match and opens the rows above it.
/// - A click picks only a row's entity. Ctrl (Cmd on macOS) adds or removes it. Shift picks the
///   rows from the active pick's to it. A click below the rows, or the Entity menu, unpicks. The
///   entity picked last is the active one, and the Inspector panel shows it.
/// - A row's context menu, the one below the rows, the + menu and the Entity menu create entities
///   and pick them. Each makes an empty entity, or a preset from a submenu: a light, a camera, a
///   sprite, a text, a particle emitter or a rigid body with a box collider. A root goes where the
///   link says ([`InspectorLink::create_at`]).
/// - A row's menu and the Entity menu duplicate entities and pick the copies (also Ctrl+D, Cmd+D).
///   They also delete entities with their descendants (also the panel's Delete key, and the
///   link's [`delete`](InspectorLink::delete)). Each acts on all picked at once as one edit.
///   Entities under another picked one go with it.
/// - A row's menu also renames its entity in its row, copies its ID and moves it to the roots.
/// - Dragging a row onto another makes its entity that one's last child. Dragging it onto the space
///   below the rows makes it a root. Each keeps its place in the world, as
///   [`Operation::ReparentInPlace`] says.
/// - A double click, or the menu's Frame in View, frames the entity through the link, as
///   [`InspectorLink::framed`] says.
/// - While the panel has the keys (from a press in it until a press elsewhere), F frames the
///   picked entities, F2 renames the active one and Delete deletes them. Backspace deletes too,
///   because a Mac keyboard's delete key is Backspace.
///
/// # Inspector
///
/// The active entity's components, each field with a widget for its type and hints.
///
/// - A widget's change sets the field as an edit, like [`World::set_field`], checking the value.
///   A refused value shows beside its field. It is logged above the components, like a refused
///   operation.
/// - An enum switches variant from a choice of them. The new variant gets the fields it last had
///   while the entity was drawn, else their defaults. An option's checkbox turns it off, or on to
///   what it last held while the entity was drawn, else its default.
/// - Each vector component (set at its own path) and rotation angle has a button of its axis. The
///   button resets it to its default.
/// - The Add Component menu, below the components, adds one with its type's default. The menu
///   beside each header copies the component, pastes the value copied onto every picked entity
///   with one, as one edit, and removes it. A copy outlives the pick and the world.
/// - An entity of a prefab's instance says which instance. It marks each own component and field
///   that differs from its prefab's, and each component the prefab doesn't give, as the tool
///   API's `entity` finds them. It marks them strong and with a bar of the selection's color. A
///   marked field's or component's menu reverts it. An outermost instance's root has Unlink.
/// - The Edit menu, Ctrl+Z (Cmd+Z) and Ctrl+Shift+Z or Ctrl+Y undo and redo. A drag or a typed
///   number is one edit. A step can be refused for another author's later set of what it changes
///   (`ops.overwrites`). Then Undo anyway (or Redo anyway) shows beside the refusal, and forces it.
/// - The Edit and Entity menus' keys act in any panel, unless another layer has them
///   ([`InspectorLink::leave_keys`]).
///
/// # Edits and worlds
///
/// The panels' edits, operations, undos and redos are those of author `inspector`. This is like a
/// tool API client's edits being its own, and a client may undo them as that author's. The run
/// applies each frame's edits as the next frame starts, between ticks, stopped or playing, like a
/// client's:
///
/// - A recording keeps them, and a lockstep peer applies them at the same tick. A server's client
///   refuses them (`net.no_edit`), because its server's next state would take them away.
/// - What they create is the open scene's, and they leave it unsaved.
/// - While a copy plays, edits pass through to the world as edited when [`Play::Kept`] is active
///   so `stop` keeps them, or change only the playing copy while [`Play::CopyOnly`] is active, as
///   the link says ([`InspectorLink::playing`]).
///
/// Until an edit applies, a set field is drawn as the set will make it. A refusal, a pick of what
/// the edit made and the Edit menu's names show only once it applies.
///
/// A world cleared, replaced, restored or renewed is another world ([`World::serial`]). Its log of
/// the author's edits starts afresh. The Inspector then unpicks, closes every row, and drops what
/// it waits for of the earlier world. It does so as it next updates, or at once when the run calls
/// [`restored`](Layer::restored). The run calls it after putting a world in place (a snapshot's
/// restore, a lockstep joiner's, the tool API's `stop`) or renewing it (`scene new`, `scene open`).
/// When the very world it left comes back, as when `stop` restores the world as edited, its pick
/// and open rows are as they were, and its log has its edits. A SyncTest's copy of the world isn't
/// another world: each tick runs again on it, and the edits apply before the tick.
///
/// Another layer picks and edits like the panels through the [`InspectorLink`] from
/// [`link`](Self::link).
///
/// # Remote
///
/// A remote Inspector ([`remote`](Self::remote)) shows the world of the game its link reaches
/// ([`InspectorLink::reach`]), not the app's own, a few times a second. It edits through the tool
/// API as the game's client:
///
/// - Its sets of a gesture join like the log's.
/// - Its Edit menu undoes and redoes the client's edits.
/// - The panels draw what waits for the game's answers as it will be.
/// - A row's context menu saves the entity and its descendants as a prefab, linked in their
///   place, through the API's `save_prefab`. A game's own Inspector doesn't offer it, because a
///   save writes files that neither a replay nor a lockstep peer of its edits would have.
#[derive(Default)]
pub struct Inspector {
    /// The ID of the entity picked last, the active one.
    ///
    /// The ID outlives the entity: a despawned pick is still named by it. `others` were picked with
    /// it, in pick order. `others` is empty unless one is active.
    picked: Option<EntityId>,
    others: Vec<EntityId>,
    /// The open rows of the Entities tree, by ID.
    ///
    /// IDs outlive entities, so an entity an undo gives back comes back open.
    expanded: HashSet<EntityId>,
    /// The component type the Entities panel lists; all entities if `None`.
    with: Option<String>,
    find: String,
    /// Why the last ID or name entered in Find found no entity.
    not_found: Option<String>,
    /// Whether Find shows in place of the rest of the header.
    ///
    /// `focus_find` says whether Find takes the keys as it next shows (as it opens).
    finding: bool,
    focus_find: bool,
    renaming: Option<Renaming>,
    /// Whether the Entities panel has the keys: from a press in it until a press elsewhere.
    keys: bool,
    /// The last value refused of each field of the picked entity.
    refusals: Vec<Refusal>,
    /// The serial of the world the pick and open rows belong to.
    ///
    /// It is found when the Inspector attached, or at the last update or restore. At the next one,
    /// another serial puts the pick and open rows aside.
    world: Option<u64>,
    /// The pick and open rows of the world last left, which come back if it does.
    left: Option<Left>,
    /// Why the last operation, undo or redo was refused, until the next edit, operation, undo or
    /// redo.
    not_done: Option<String>,
    /// The forced step the panel offers beside `not_done`: an undo or redo refused for another
    /// author's later set, until the next edit, operation, undo or redo.
    forcible: Option<Step>,
    /// The edits the panels and the link made, in order, until the run says what each did.
    sent: Vec<Sent>,
    /// The gesture of the edit going on, if a set began it, by the number the run's queue drew.
    ///
    /// The next set joins it.
    gesture: Option<u64>,
    /// Which panels and menus it shows: the debug overlays' choice, else all.
    pub(crate) showing: Showing,
    /// Whose edit goes on, if a set was queued since the last seal, operation, undo or redo.
    ///
    /// A seal, operation, undo or redo ends the edit. A seal queued with no edit going on would end
    /// none.
    open: Option<Gesture>,
    /// The field whose widget the panels last set by ([`field_set`]). A set by another's ends their
    /// edit going on.
    last_set: Option<(EntityId, String, String)>,
    /// What it shares with its links.
    link: Rc<RefCell<Linked>>,
    remote: Option<Remote>,
    /// The component value last copied, by its type's name, for Paste Component Values.
    ///
    /// It outlives the pick and the world, so a value goes from one scene's entity to another's.
    copied: Option<(String, Value)>,
    /// Whether the local Inspector's edits currently target only the playing copy (`Play::CopyOnly`).
    local_play: bool,
}

/// What the Inspector had of a world it left, by serial.
struct Left {
    world: u64,
    picked: Option<EntityId>,
    others: Vec<EntityId>,
    expanded: HashSet<EntityId>,
}

/// The name being typed into an entity's row.
///
/// It lasts from F2 or its row's Rename until Enter or a click elsewhere names the entity, or
/// Escape or another pick leaves it.
struct Renaming {
    id: EntityId,
    name: String,
    /// Whether its field is yet to take the keys.
    ///
    /// The field takes them when first drawn, with its text all selected.
    focus: bool,
}

/// Whose gesture an edit going on is.
///
/// The panels' gesture ends with their input, or as they set another field. The link's gesture ends
/// with its seal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    Panels,
    Link,
}

const UNDO: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, egui::Key::Z);

/// The Edit menu shows the first.
const REDO: [KeyboardShortcut; 2] = [
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::SHIFT), egui::Key::Z),
    KeyboardShortcut::new(Modifiers::COMMAND, egui::Key::Y),
];

/// Like Hazel's Ctrl+D.
const DUPLICATE: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, egui::Key::D);

/// The Entities panel's own keys while it has them, like other editors' hierarchies.
const FRAME: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, egui::Key::F);
const RENAME: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, egui::Key::F2);
/// Delete or Backspace, the menus naming the first.
///
/// A Mac keyboard's delete key is Backspace, and its Delete is fn+delete.
const DELETE: [KeyboardShortcut; 2] = {
    let delete = KeyboardShortcut::new(Modifiers::NONE, egui::Key::Delete);
    let backspace = KeyboardShortcut::new(Modifiers::NONE, egui::Key::Backspace);
    if cfg!(target_os = "macos") {
        [backspace, delete]
    } else {
        [delete, backspace]
    }
};

/// An undo or redo.
///
/// It comes from the Edit menu or its keys. Or the button beside its refusal (`ops.overwrites`)
/// forces it over another author's later set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Undo,
    Redo,
    ForceUndo,
    ForceRedo,
}

/// The author of the game's own Inspector's edits, like a client is of its own.
///
/// The tool API's `edits`, `undo` and `redo` name it so.
pub(crate) const AUTHOR: &str = "inspector";

/// An edit the panels or the link made, until the run says what it did.
struct Sent {
    /// Its tag in the run's queue.
    tag: u64,
    what: Sending,
}

/// What a sent edit does, for the Inspector to show its answer.
enum Sending {
    /// A set of the field `edit` names of the entity with ID `id`, the link's if `linked`.
    Set {
        id: EntityId,
        edit: Edit,
        linked: bool,
    },
    Step(Step),
    /// Operations as one edit.
    ///
    /// Holds the first operation's entity and words, which a refusal names. If the first is an add
    /// or a remove, also holds the component it adds (`true`) or removes. If it is a prefab
    /// revert, holds the reverted component/path.
    Operations {
        entity: Option<EntityId>,
        said: String,
        change: Option<(EntityId, String, bool)>,
        revert: Option<Reverting>,
    },
}

/// What a frame's input in the panels' windows says of the edits.
///
/// - A press starts an edit.
/// - A release ends one.
/// - A widget having the pointer or keys keeps one going.
/// - Keys may ask for a step or a duplicate.
#[derive(Default)]
struct Cues {
    pressed: bool,
    released: bool,
    held: bool,
    step: Option<Step>,
    duplicate: bool,
}

impl Cues {
    /// Adds `egui`'s input as the drawing window has it, a torn-off panel's or the main one.
    ///
    /// Its keys ask for a step or duplicate while the Inspector has its `keys`, unless a text field
    /// there has them. A text field's keys undo its text.
    fn read(&mut self, egui: &egui::Context, keys: bool) {
        let pointer =
            egui.input(|input| (input.pointer.any_pressed(), input.pointer.any_released()));
        self.pressed |= pointer.0;
        self.released |= pointer.1;
        self.held |= egui.egui_is_using_pointer() || egui.egui_wants_keyboard_input();
        if !keys || egui.text_edit_focused() {
            return;
        }
        egui.input_mut(|input| {
            // Redo goes first, because a shortcut matches with Shift held as well.
            if self.step.is_none() {
                if REDO.iter().any(|redo| input.consume_shortcut(redo)) {
                    self.step = Some(Step::Redo);
                } else if input.consume_shortcut(&UNDO) {
                    self.step = Some(Step::Undo);
                }
            }
            self.duplicate |= input.consume_shortcut(&DUPLICATE);
        });
    }
}

/// A value [`World::set_field`] refused, at `path` of `component`.
struct Refusal {
    component: String,
    path: String,
    message: String,
}

/// A field to set, found as the Inspector panel draws, sent as an edit.
#[derive(Clone, Debug)]
struct Edit {
    component: String,
    path: String,
    value: Value,
}

/// The field whose widget made the set `edit` of the entity with ID `id`, by entity, component and
/// path. That's `angle` where one of a rotation's set the whole.
fn field_set(id: EntityId, edit: &Edit, angle: Option<&str>) -> (EntityId, String, String) {
    let angle = angle.filter(|_| matches!(edit.value, Value::Quat(_)));
    let path = angle.unwrap_or(&edit.path).to_owned();
    (id, edit.component.clone(), path)
}

/// Which of the Inspector's panels and menus show: all, unless the debug overlays hold it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Showing {
    pub(crate) entities: bool,
    pub(crate) inspector: bool,
    /// The Edit and Entity menus. Their keys work either way.
    pub(crate) menus: bool,
}

impl Default for Showing {
    fn default() -> Self {
        Self {
            entities: true,
            inspector: true,
            menus: true,
        }
    }
}

/// What a pass of the panels found to do, for [`Inspector::queue`].
///
/// That is widgets' sets of the picked entity's fields, menu and Ctrl+D operations, input cues,
/// and the Edit menu's step.
#[derive(Default)]
struct Pass {
    sets: Vec<Edit>,
    /// The path of the angle whose widget set its whole rotation in `sets`, if one did.
    angle: Option<String>,
    /// Creates, duplicates, deletes, adds, removes, reverts and unlinks.
    operations: Vec<Command>,
    /// The entities the Entities menus chose to save as prefabs.
    ///
    /// Only a remote Inspector's menus choose any, per `Inspected::saves_prefabs`.
    saves: Vec<EntityId>,
    cues: Cues,
    chosen: Option<Step>,
    /// A component's value its menu copied, by the type's name.
    copied: Option<(String, Value)>,
    /// The Entities panel's visible row window and component filter, for lazy remote fetching.
    view: Option<EntitiesView>,
    /// A Find request submitted against a remote world.
    find: Option<FindRequest>,
    /// Entities whose ancestors need remote expansion (e.g. Find by ID).
    reveal: Vec<EntityId>,
}

impl Layer for Inspector {
    /// Notes the world it shows from the start, because a stopped run may get edits before its
    /// first update.
    fn attach(&mut self, cx: &mut Context) {
        if self.remote.is_none() {
            self.world = Some(cx.world().serial());
        }
    }

    /// Goes to the world now in place, if it's another, at once instead of at the next update.
    ///
    /// Called when:
    ///
    /// - The tool API's `stop` brings back the world as edited. Its pick and open rows come back.
    /// - The API's `scene new` or `scene open` renews the world.
    /// - A run restored from a snapshot starts.
    /// - A lockstep joiner's world gives way to its host's.
    fn restored(&mut self, cx: &mut Context) {
        let serial = cx.world().serial();
        if self.remote.is_none() && self.world != Some(serial) {
            self.swap_to(serial);
        }
    }

    /// Goes to the world in place, if it's another, as when a copy that plays has taken its place.
    ///
    /// Then takes what the run did with the edits sent: a refusal shows, and what an operation
    /// made is picked.
    fn update(&mut self, cx: &mut Context, _: Duration) {
        // The app's own world isn't the one it shows.
        if self.remote.is_some() {
            return;
        }
        self.follow_world(cx.world().serial());
        let (world, _, authored) = cx.authoring(AUTHOR);
        self.answered(world, authored);
        self.share_picks();
    }

    fn dev_ui(&mut self, cx: &mut Context, ui: &mut DevUi<'_>) {
        let _zone = gg_core::zone!("inspector");
        // Taken apart, so the remote is what the panels show while they change the rest.
        let mut remote = self.remote.take();
        if let Some(remote) = &mut remote {
            remote.update(self);
        }
        let (world, log, authored) = cx.authoring(AUTHOR);
        let source: &dyn Inspected = match &remote {
            Some(remote) => remote,
            None => world,
        };
        self.follow(source);
        let mut pass = Pass::default();
        let labels = match &remote {
            Some(remote) => remote.pending(self.picked),
            None => self.pending(log),
        };
        let showing = self.showing;
        if showing.menus {
            ui.menu("Edit", |ui| pass.chosen = self.edit_menu(ui, &labels));
            ui.menu("Entity", |ui| {
                self.entity_menu(source, ui, &mut pass.operations)
            });
        }
        if showing.entities {
            ui.panel("Entities", |ui| self.entities(source, ui, &mut pass));
        }
        if showing.inspector {
            ui.panel("Inspector", |ui| {
                // Again: the Entities panel may just have changed the pick.
                let pending = match &remote {
                    Some(remote) => remote.pending(self.picked),
                    None => self.pending(log),
                };
                let play = self.link.borrow().play;
                // A new panel floats smaller than its contents.
                let scroll = egui::ScrollArea::vertical();
                scroll.show(ui, |ui| self.inspect(source, ui, &mut pass, &pending, play));
            });
        }
        // The Edit and Entity menus' keys, wherever the panels are.
        pass.cues.read(ui.egui(), self.has_keys());
        self.duplicate_picked(source, &mut pass);
        // Every pass goes out, even one egui discards, because only that pass had the frame's
        // input. Empty passes go too, because their cues end an edit.
        match &mut remote {
            Some(remote) => remote.send(pass, self),
            None => self.queue(world, pass, authored),
        }
        self.share_picks();
        let linked = &mut *self.link.borrow_mut();
        linked.placed = remote
            .as_ref()
            .and_then(|remote| remote.placed(self.picked));
        linked.along = remote
            .as_ref()
            .and_then(|remote| remote.along(&linked.picks));
        linked.component = (remote.as_ref().zip(linked.wanted.as_deref()))
            .and_then(|(remote, name)| remote.component(self.picked, name));
        self.remote = remote;
    }
}

impl Inspector {
    /// A link for another layer to pick and edit like the panels. Each is a clone of one the
    /// Inspector shares.
    pub fn link(&self) -> InspectorLink {
        InspectorLink(self.link.clone())
    }

    /// Whether its keys act: unless another layer has them ([`InspectorLink::leave_keys`]).
    fn has_keys(&self) -> bool {
        !self.link.borrow().keys_left
    }

    /// A remote Inspector, which shows the world of the game its link reaches.
    ///
    /// It shows that world ([`InspectorLink::reach`]), not the app's own. It edits it as the game's
    /// client `client`. `client` is the author of the edits its Edit menu undoes and redoes.
    pub fn remote(client: &str) -> Self {
        Self {
            remote: Some(Remote::new(client)),
            ..Self::default()
        }
    }

    /// What waits for the run.
    ///
    /// - Sets of the picked entity's fields sent and not yet answered, then the link's since the
    ///   last pass (sent after them).
    /// - Adds and removes sent.
    /// - The edits `log`, the author's, would undo and redo next.
    fn pending(&self, log: Option<&Log>) -> Pending {
        let id = self.picked;
        let sent = self.sent.iter().filter_map(|sent| match &sent.what {
            Sending::Set { id: set, edit, .. } if Some(*set) == id => Some(edit.clone()),
            _ => None,
        });
        let linked = self.link.borrow();
        let linking = linked.pending.iter().filter_map(|linking| match linking {
            Linking::Set(set, edit) if Some(*set) == id => Some(edit.clone()),
            _ => None,
        });
        let changes = self.sent.iter().filter_map(|sent| match &sent.what {
            Sending::Operations { change, .. } => change.clone(),
            _ => None,
        });
        let reverts = self.sent.iter().filter_map(|sent| match &sent.what {
            Sending::Operations { revert, .. } => revert.clone(),
            _ => None,
        });
        let first = |edit: Option<&[Operation]>| edit.and_then(<[_]>::first).map(|o| o.to_string());
        Pending {
            waiting: sent.chain(linking).collect(),
            changes: changes.collect(),
            reverts: reverts.collect(),
            undo: first(log.and_then(Log::undoable)),
            redo: first(log.and_then(Log::redoable)),
        }
    }

    /// Makes the pick the link asked for since the last pass, before the panels draw.
    ///
    /// - A living entity's ID picks it and opens the rows above it, like Find.
    /// - An ID not yet known to be alive, like an entity's a game just made, picks it too. A remote
    ///   Inspector opens the rows above it when its read comes.
    /// - Any other ID, or none, unpicks.
    ///
    /// A debug build first checks the link's sets against the world's types (the link has none,
    /// per [`InspectorLink::set`]), once it shows the world. It shows a game's world once the
    /// game's types are read.
    fn follow(&mut self, world: &dyn Inspected) {
        if cfg!(debug_assertions) && world.waiting().is_none() {
            for linking in &self.link.borrow().pending {
                if let Linking::Set(_, edit) = linking {
                    assert!(
                        links_field(world.types(), edit),
                        "a link sets a field of a component's own other than a struct, or a \
                         component of a vector that's one; got `{}` of `{}`",
                        edit.path,
                        edit.component
                    );
                }
            }
        }
        let Some(pick) = self.link.borrow_mut().pick.take() else {
            return;
        };
        let alive = |id: &EntityId| world.alive(*id) != Some(false);
        match pick {
            Picking::Only(ids) => {
                let ids: Vec<EntityId> = ids.into_iter().filter(alive).collect();
                for &id in &ids {
                    self.open_ancestors(world, id);
                }
                self.pick_all(ids);
            }
            Picking::Toggle(id) if alive(&id) => {
                self.toggle(id);
                self.open_ancestors(world, id);
            }
            Picking::Toggle(_) => {}
        }
    }

    /// Draws the Edit menu: Undo and Redo, each naming its edit from `pending`.
    ///
    /// Returns the one clicked.
    fn edit_menu(&self, ui: &mut egui::Ui, pending: &Pending) -> Option<Step> {
        let items = [
            (Step::Undo, "Undo", &pending.undo, UNDO),
            (Step::Redo, "Redo", &pending.redo, REDO[0]),
        ];
        let mut chosen = None;
        for (step, name, edit, shortcut) in items {
            let label = match edit {
                Some(edit) => format!("{name} {edit}"),
                None => name.to_owned(),
            };
            let shortcut = ui.ctx().format_shortcut(&shortcut);
            let item = egui::Button::new(label).shortcut_text(shortcut);
            if ui.add_enabled(edit.is_some(), item).clicked() {
                chosen = Some(step);
            }
        }
        chosen
    }

    /// Draws the items that create an entity, as the last of `parent`'s children or a root.
    ///
    /// The first, `empty`, makes an empty entity. A submenu after it, Create Child or Create
    /// Entity, makes a [`Preset`]: a light, a camera, a sprite, a text, a particle emitter or a
    /// rigid body with a box collider. A preset `world` can't make shows disabled, saying why on
    /// hover. Both are off unless `enabled`. A root goes where the link last said
    /// ([`InspectorLink::create_at`]). The create chosen goes in `operations`.
    fn create_items(
        &self,
        world: &dyn Inspected,
        ui: &mut egui::Ui,
        empty: &str,
        parent: Option<EntityId>,
        enabled: bool,
        operations: &mut Vec<Command>,
    ) {
        let at = self.link.borrow().create_at.unwrap_or(DVec3::ZERO);
        let made = |preset: Preset| preset.create(world, parent, at);
        if ui.add_enabled(enabled, egui::Button::new(empty)).clicked()
            && let Ok(create) = made(Preset::Empty)
        {
            operations.push(create);
        }
        let submenu = match parent {
            Some(_) => "Create Child",
            None => "Create Entity",
        };
        ui.add_enabled_ui(enabled, |ui| {
            ui.menu_button(submenu, |ui| {
                for preset in Preset::MENU {
                    let item = egui::Button::new(preset.name());
                    match made(preset) {
                        Ok(create) => {
                            if ui.add(item).clicked() {
                                operations.push(create);
                            }
                        }
                        Err(why) => {
                            ui.add_enabled(false, item).on_disabled_hover_text(why);
                        }
                    }
                }
            })
        });
    }

    /// The Entity menu; the operation chosen goes in `operations`.
    ///
    /// - Create Empty and Create Entity's presets make a root
    ///   ([`create_items`](Self::create_items)).
    /// - While an entity is picked, Unpick unpicks all.
    /// - While the active one is alive, Create Empty Child and Create Child's presets make its
    ///   child.
    /// - While one picked is alive, Duplicate (like Ctrl+D) and Delete act on those picked and
    ///   their descendants, each as one edit.
    fn entity_menu(
        &mut self,
        world: &dyn Inspected,
        ui: &mut egui::Ui,
        operations: &mut Vec<Command>,
    ) {
        let live = self.picked.filter(|&id| world.alive(id) == Some(true));
        let uppermost = self.uppermost(world);
        let any = !uppermost.is_empty();
        self.create_items(world, ui, "Create Empty", None, true, operations);
        let child = live.is_some();
        self.create_items(world, ui, "Create Empty Child", live, child, operations);
        let shortcut = ui.ctx().format_shortcut(&DUPLICATE);
        let duplicate = egui::Button::new("Duplicate").shortcut_text(shortcut);
        let duplicate = ui.add_enabled(any, duplicate);
        let delete = ui.add_enabled(any, egui::Button::new("Delete"));
        // A despawned pick unpicks too: it stays picked for an undo to bring it back.
        let unpick = ui.add_enabled(self.picked.is_some(), egui::Button::new("Unpick"));
        if unpick.clicked() {
            self.unpick();
        }
        if any && duplicate.clicked() {
            operations.push(Command::Duplicate(uppermost.clone()));
        }
        if any && delete.clicked() {
            operations.push(Command::Delete(uppermost));
        }
    }

    /// Has `pass` duplicate the picked entities alive in `world`, if its input's Ctrl+D asks.
    fn duplicate_picked(&self, world: &dyn Inspected, pass: &mut Pass) {
        let uppermost = self.uppermost(world);
        if pass.cues.duplicate && !uppermost.is_empty() {
            pass.operations.push(Command::Duplicate(uppermost));
        }
    }

    /// Sends a pass of the panels to `authored`, the run's queue, as edits of the world `world`.
    ///
    /// It sends, in order:
    ///
    /// 1. What the link did since the last pass, because its events came before the pass's input.
    ///    The link's sets are one edit from its gesture's first set to its seal. Each of its
    ///    creates ends the edit going on.
    /// 2. The pass's sets of the picked entity's fields. Those of one field are one edit from a
    ///    pointer press to its release, or while a widget has the keys, so a drag or typed number
    ///    is one edit. Numbers typed with Tab between their fields are an edit each.
    /// 3. Its operations, each ending the edit going on.
    /// 4. The Edit menu's or a key's step.
    ///
    /// Each gesture's first set ends the other gesture's edit going on. The pass's input ends only
    /// the panels' own. A component's value the pass copied is kept for a paste.
    fn queue(&mut self, world: &World, pass: Pass, authored: &mut Authored) {
        // Only a remote Inspector uses saves, view windows, remote find, or remote reveal.
        let Pass {
            sets,
            angle,
            operations,
            cues,
            chosen,
            saves: _,
            copied,
            view: _,
            find: _,
            reveal: _,
        } = pass;
        if copied.is_some() {
            self.copied = copied;
        }
        // Flipping between kept and play-only ends any open gesture so no edit mixes the two.
        let play = matches!(self.link.borrow().play, Play::CopyOnly);
        if self.local_play != play {
            self.end();
            self.local_play = play;
        }
        let mut linked = mem::take(&mut self.link.borrow_mut().pending);
        for linking in linked.drain(..) {
            match linking {
                Linking::Set(id, edit) => {
                    self.seal(Gesture::Panels);
                    self.set(world, authored, id, edit, true);
                    self.open = Some(Gesture::Link);
                }
                Linking::Create(components) => {
                    let parent = None;
                    self.operate(world, authored, Command::Create { parent, components });
                }
                Linking::Delete => {
                    let uppermost = self.uppermost(world);
                    if !uppermost.is_empty() {
                        self.operate(world, authored, Command::Delete(uppermost));
                    }
                }
                Linking::Seal => self.seal(Gesture::Link),
            }
        }
        // The emptied list is kept for its memory.
        self.link.borrow_mut().pending = linked;
        // This comes before this pass's sets, because a press begins another edit, even while a
        // text field has the keys.
        if cues.pressed {
            self.seal(Gesture::Panels);
        }
        if let Some(id) = self.picked
            && !sets.is_empty()
        {
            self.seal(Gesture::Link);
            for edit in sets {
                let field = Some(field_set(id, &edit, angle.as_deref()));
                if self.last_set != field {
                    self.seal(Gesture::Panels);
                    self.last_set = field;
                }
                self.set(world, authored, id, edit, false);
                self.open = Some(Gesture::Panels);
            }
        }
        for operation in operations {
            self.operate(world, authored, operation);
        }
        if cues.released || !cues.held {
            self.seal(Gesture::Panels);
        }
        if let Some(step) = chosen.or(cues.step) {
            self.step(authored, step);
            self.link.borrow_mut().stepped += 1;
        }
    }

    /// Ends `gesture`'s edit, if it goes on, so the next set begins another.
    ///
    /// Only a set begins an edit. Seals, operations, undos and redos end it.
    fn seal(&mut self, gesture: Gesture) {
        if self.open == Some(gesture) {
            self.end();
        }
    }

    /// Ends the edit going on, whoever's gesture it is.
    fn end(&mut self) {
        self.open = None;
        self.gesture = None;
    }

    /// Sends a set of the field `edit` names, as part of the edit going on.
    ///
    /// The field is of the entity with ID `id`, the one picked as the field was drawn. The edit is
    /// the link's if `linked`. A set of an entity gone from `world` since then goes nowhere.
    fn set(
        &mut self,
        world: &World,
        authored: &mut Authored,
        id: EntityId,
        edit: Edit,
        linked: bool,
    ) {
        if world.entity(id).is_none() {
            return;
        }
        if self.picked == Some(id) {
            self.refusals
                .retain(|refusal| refusal.component != edit.component || refusal.path != edit.path);
        }
        self.not_done = None;
        self.forcible = None;
        let gesture = *self.gesture.get_or_insert_with(|| authored.draw());
        let set = Operation::Set {
            entity: id,
            component: edit.component.clone().into(),
            path: edit.path.clone(),
            value: edit.value.clone(),
        };
        let amend = edits::Edit::Amend {
            author: AUTHOR.to_owned(),
            gesture,
            operations: vec![set],
        };
        self.send(authored, amend, Sending::Set { id, edit, linked });
        if linked {
            self.link.borrow_mut().queued = true;
        }
    }

    /// Sends an undo or redo of the author's edits, ending the edit going on.
    fn step(&mut self, authored: &mut Authored, step: Step) {
        self.end();
        self.forcible = None;
        let author = AUTHOR.to_owned();
        let edit = match step {
            Step::Undo => edits::Edit::Undo {
                author,
                force: false,
            },
            Step::Redo => edits::Edit::Redo {
                author,
                force: false,
            },
            Step::ForceUndo => edits::Edit::Undo {
                author,
                force: true,
            },
            Step::ForceRedo => edits::Edit::Redo {
                author,
                force: true,
            },
        };
        self.send(authored, edit, Sending::Step(step));
    }

    /// Sends `command`'s operations as one edit of the world `world`, ending the edit going on.
    ///
    /// No operations (a reparent where the entity already is) sends nothing.
    fn operate(&mut self, world: &World, authored: &mut Authored, command: Command) {
        self.end();
        self.forcible = None;
        let mut change = None;
        let mut revert = None;
        let operations = match command {
            Command::Create { parent, components } => vec![Operation::Create {
                entity: None,
                parent,
                components,
            }],
            Command::Delete(entities) => (entities.into_iter())
                .map(|entity| Operation::Delete { entity })
                .collect(),
            Command::Duplicate(entities) => (entities.into_iter())
                .map(|entity| Operation::Duplicate {
                    entity,
                    copies: Vec::new(),
                })
                .collect(),
            Command::Add(entity, component, value) => {
                self.forget(entity, &component);
                change = Some((entity, component.clone(), true));
                let component = component.into();
                vec![Operation::Add {
                    entity,
                    component,
                    value,
                }]
            }
            Command::Remove(entity, component) => {
                self.forget(entity, &component);
                change = Some((entity, component.clone(), false));
                let component = component.into();
                vec![Operation::Remove { entity, component }]
            }
            Command::Revert(entity, component, path) => {
                self.forget(entity, &component);
                revert = Some(Reverting {
                    id: entity,
                    component: component.clone(),
                    path: path.clone(),
                });
                let component = component.into();
                vec![Operation::Revert {
                    entity,
                    component,
                    path,
                }]
            }
            Command::Unlink(entity) => vec![Operation::Unlink { entity }],
            Command::Paste(entities, component, value) => (entities.into_iter())
                .map(|entity| Operation::Set {
                    entity,
                    component: component.clone().into(),
                    path: String::new(),
                    value: value.clone(),
                })
                .collect(),
            Command::Reparent(entity, parent) => {
                vec![Operation::ReparentInPlace { entity, parent }]
            }
            // A set of the name it has, or an add of one. The log undoes both alike.
            Command::Rename(entity, name) => vec![match Inspected::name(world, entity) {
                Some(_) => Operation::Set {
                    entity,
                    component: "Name".into(),
                    path: "0".to_owned(),
                    value: Value::String(name),
                },
                None => Operation::Add {
                    entity,
                    component: "Name".into(),
                    value: Name(name).to_value(),
                },
            }],
        };
        let Some(first) = operations.first() else {
            return;
        };
        let (entity, said) = (first.entity(), first.to_string());
        let apply = edits::Edit::Apply {
            author: AUTHOR.to_owned(),
            operations,
        };
        let what = Sending::Operations {
            entity,
            said,
            change,
            revert,
        };
        self.send(authored, apply, what);
    }

    /// Puts `edit` in `authored`, the run's queue, keeping `what` it does until the run answers.
    fn send(&mut self, authored: &mut Authored, edit: edits::Edit, what: Sending) {
        let tag = authored.draw();
        let play = match edit {
            edits::Edit::Undo { .. } | edits::Edit::Redo { .. } => false,
            _ => self.local_play,
        };
        authored.push(tag, edit, play);
        self.sent.push(Sent { tag, what });
    }

    /// Takes what the run did with the edits sent, from `authored`, in order, as of the world
    /// `world`.
    ///
    /// A refusal shows and is logged. A set's refusal shows beside its field while its entity is
    /// picked. An operation's, undo's or redo's shows above the components.
    ///
    /// An operation that made entities picks those it made that aren't under another it made (a
    /// copy, not its descendants). The last is active. Their ancestors' rows open.
    fn answered(&mut self, world: &World, authored: &mut Authored) {
        if self.sent.is_empty() {
            return;
        }
        let mut i = 0;
        while let Some(&(tag, _)) = authored.done.get(i) {
            let Some(at) = self.sent.iter().position(|sent| sent.tag == tag) else {
                i += 1;
                continue;
            };
            let (_, done) = authored.done.remove(i);
            let sent = self.sent.remove(at);
            self.answer(world, sent.what, done);
        }
        let linked =
            (self.sent.iter()).any(|sent| matches!(sent.what, Sending::Set { linked: true, .. }));
        self.link.borrow_mut().queued = linked;
    }

    fn answer(&mut self, world: &World, what: Sending, done: Result<Done>) {
        match (what, done) {
            (Sending::Set { id, edit, .. }, Err(error)) => {
                let Edit {
                    component, path, ..
                } = edit;
                gg_core::log_warn!(
                    error,
                    entity = %id,
                    component = component.as_str(),
                    path = path.as_str(),
                    "{error:#}"
                );
                if self.picked == Some(id) {
                    self.refuse(world, id, component, path, error.to_string());
                }
            }
            (Sending::Set { .. }, Ok(_)) => {}
            (Sending::Step(step), done) => {
                let refused = done.err();
                self.forcible =
                    (refused.as_ref()).and_then(|error| forcing(step, error.code().as_str()));
                self.not_done = refused.map(|error| error.to_string());
            }
            (Sending::Operations { entity, said, .. }, Err(error)) => {
                if let Some(entity) = entity {
                    gg_core::log_warn!(error, entity = %entity, operation = %said, "{error:#}");
                } else {
                    gg_core::log_warn!(error, operation = %said, "{error:#}");
                }
                self.not_done = Some(error.to_string());
            }
            (Sending::Operations { .. }, Ok(done)) => {
                self.not_done = None;
                let Done::Applied(mut made) = done else {
                    return;
                };
                let all = made.clone();
                made.retain(|&id| {
                    Inspected::parent(world, id).is_none_or(|parent| !all.contains(&parent))
                });
                if made.is_empty() {
                    return;
                }
                for &id in &made {
                    self.open_ancestors(world, id);
                }
                self.pick_all(made);
            }
        }
    }

    /// Forgets the values `entity`'s `component` refused, if `entity` is picked.
    ///
    /// An add or remove makes the component anew.
    fn forget(&mut self, entity: EntityId, component: &str) {
        if self.picked == Some(entity) {
            self.refusals
                .retain(|refusal| refusal.component != component);
        }
    }

    fn pick(&mut self, id: EntityId) {
        self.pick_all([id]);
    }

    /// Picks only `ids`, in order, with the last the active one. No IDs unpicks.
    fn pick_all(&mut self, ids: impl IntoIterator<Item = EntityId>) {
        let mut ids: Vec<EntityId> = ids.into_iter().collect();
        let active = ids.pop();
        self.others.clear();
        for id in ids {
            if Some(id) != active && !self.others.contains(&id) {
                self.others.push(id);
            }
        }
        self.activate(active);
    }

    fn unpick(&mut self) {
        self.others.clear();
        self.activate(None);
    }

    /// Makes `id` the active pick, forgetting the previous one's refusals if it differs.
    fn activate(&mut self, id: Option<EntityId>) {
        if self.picked != id {
            self.picked = id;
            self.refusals.clear();
        }
    }

    /// Adds `id` as the active pick, moving it from `others` if it's there.
    fn add(&mut self, id: EntityId) {
        self.others.retain(|&other| other != id);
        if let Some(active) = self.picked.filter(|&active| active != id) {
            self.others.push(active);
        }
        self.activate(Some(id));
    }

    /// Adds `id` as the active pick, or takes it out if picked.
    ///
    /// If `id` was the active pick, the one picked before it becomes active.
    fn toggle(&mut self, id: EntityId) {
        if self.picked == Some(id) {
            let before = self.others.pop();
            self.activate(before);
        } else if self.others.contains(&id) {
            self.others.retain(|&other| other != id);
        } else {
            self.add(id);
        }
    }

    /// Every entity picked, in pick order, the active one last.
    fn picks(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.others.iter().copied().chain(self.picked)
    }

    fn is_picked(&self, id: EntityId) -> bool {
        self.picked == Some(id) || self.others.contains(&id)
    }

    /// The picked entities alive in `world` with no picked ancestor, in pick order.
    ///
    /// A delete or duplicate of all picks acts on these. A pick under another goes or is copied
    /// with it.
    fn uppermost(&self, world: &dyn Inspected) -> Vec<EntityId> {
        let picks = self.picks().filter(|&id| world.alive(id) == Some(true));
        picks.filter(|&id| !self.under_a_pick(world, id)).collect()
    }

    /// Whether an ancestor of `id` is picked.
    ///
    /// It stops at a repeat, because a hierarchy built from reads of a game's world at two moments
    /// may loop.
    fn under_a_pick(&self, world: &dyn Inspected, id: EntityId) -> bool {
        let mut met = HashSet::from([id]);
        let mut up = world.parent(id);
        while let Some(parent) = up.filter(|&parent| met.insert(parent)) {
            if self.is_picked(parent) {
                return true;
            }
            up = world.parent(parent);
        }
        false
    }

    fn share_picks(&self) {
        let linked = &mut *self.link.borrow_mut();
        linked.picked = self.picked;
        linked.picks.clear();
        linked.picks.extend(self.picks());
    }

    /// Goes to the world with `serial`, if it's another than the one it showed.
    fn follow_world(&mut self, serial: u64) {
        if self.world.is_some_and(|world| world != serial) {
            self.swap_to(serial);
        }
        self.world = Some(serial);
    }

    /// Goes to the other world with `serial`.
    ///
    /// The pick, rows, edits sent and the link's requests since the last pass name entities of the
    /// old world, not this one. IDs may still match, as when a scene reopens. The pick and rows go
    /// aside for their world to find if it comes back. A pick and rows set aside earlier come back
    /// if they're this world's. Otherwise they go, because their world never will come back.
    fn swap_to(&mut self, serial: u64) {
        let left = self.world.map(|world| Left {
            world,
            picked: self.picked,
            others: mem::take(&mut self.others),
            expanded: mem::take(&mut self.expanded),
        });
        self.unpick();
        if let Some(back) = self.left.take().filter(|left| left.world == serial) {
            self.picked = back.picked;
            self.others = back.others;
            self.expanded = back.expanded;
        }
        self.left = left;
        self.world = Some(serial);
        self.not_done = None;
        self.not_found = None;
        self.renaming = None;
        self.end();
        self.sent.clear();
        let linked = &mut *self.link.borrow_mut();
        linked.pick = None;
        linked.pending.clear();
        linked.queued = false;
    }

    /// Opens `id`'s ancestors' rows so the tree shows its own.
    ///
    /// It stops at a repeat, because a hierarchy built from reads of a game's world at two moments
    /// may loop.
    fn open_ancestors(&mut self, world: &dyn Inspected, id: EntityId) {
        let mut met = HashSet::from([id]);
        let mut up = world.parent(id);
        while let Some(parent) = up.filter(|&parent| met.insert(parent)) {
            self.expanded.insert(parent);
            up = world.parent(parent);
        }
    }

    /// Draws the Inspector panel: the active pick's components.
    ///
    /// - At the top, while a copy plays, how edits go, as `play` says.
    /// - Above the components, how many are picked, if several.
    /// - Each component goes under a collapsing header with its fields' widgets, and a removal
    ///   menu beside it.
    /// - Below them, an add menu.
    ///
    /// Each is drawn as `pending` will leave it. Changed fields, menu operations and the drawing
    /// window's input cues go in `pass`.
    fn inspect(
        &self,
        world: &dyn Inspected,
        ui: &mut egui::Ui,
        pass: &mut Pass,
        pending: &Pending,
        play: Play,
    ) {
        pass.cues.read(ui.ctx(), self.has_keys());
        match play {
            Play::Stopped => {}
            Play::Kept => {
                let kept = "Playing: edits are kept in the world as edited, and Stop keeps them";
                ui.colored_label(ui.visuals().warn_fg_color, kept);
            }
            Play::CopyOnly => {
                ui.label("Playing: edits change only the copy that plays, and Stop drops them");
            }
        }
        if let Some(not_done) = &self.not_done {
            ui.label(not_done.as_str());
            let anyway = match self.forcible {
                Some(Step::ForceUndo) => Some("Undo anyway"),
                Some(Step::ForceRedo) => Some("Redo anyway"),
                _ => None,
            };
            if let Some(anyway) = anyway
                && ui.button(anyway).clicked()
            {
                pass.chosen = self.forcible;
            }
        }
        let Some(id) = self.picked else {
            ui.label("Nothing picked: pick an entity in the Entities panel");
            return;
        };
        if !self.others.is_empty() {
            let n = self.others.len() + 1;
            ui.label(format!("{n} entities picked: the last one picked is below"));
        }
        match world.alive(id) {
            Some(true) => {}
            Some(false) => {
                ui.label(format!("Entity {id} was despawned"));
                return;
            }
            None => {
                ui.label(format!("Reading entity {id}"));
                return;
            }
        }
        let heading = match world.name(id) {
            Some(name) => format!("{}, entity {id}", preview_string(&name, MAX_INLINE_STRING)),
            None => format!("Entity {id}"),
        };
        ui.label(heading);
        if let Some(children) = children(world, id) {
            ui.label(children);
        }
        let instance = world.instance(id);
        if let Some(instance) = &instance {
            instance_line(world, ui, id, instance, &mut pass.operations);
        }
        // The entity's own ID scope. Typing into one entity's field never lands in the next's.
        // Widgets keep their IDs, drags and typing as the labels above come and go.
        let scope = egui::UiBuilder::new().scope_id(ui.make_persistent_id(id));
        ui.scope_builder(scope, |ui| {
            let types = world.types();
            // A row that runs past the panel widens only its own component, not the headers after.
            let width = ui.available_width();
            for component in world.components(id) {
                // Drawn as the next tick will leave it.
                if pending.change(id, component) == Some(false) {
                    continue;
                }
                let (Some(value), Some(index)) =
                    (world.component(id, component), types.find(component))
                else {
                    continue;
                };
                let raw_overrides = instance.as_ref().and_then(|i| i.overrides.get(component));
                let filtered_overrides: Vec<String>;
                let (has_overrides, overridden) = match raw_overrides {
                    Some(fields) if !pending.reverts_component(id, component) => {
                        filtered_overrides = fields
                            .iter()
                            .filter(|field| !pending.reverts_field(id, component, field))
                            .cloned()
                            .collect();
                        let still_overridden = if fields.is_empty() {
                            true
                        } else {
                            !filtered_overrides.is_empty()
                        };
                        (still_overridden, filtered_overrides.as_slice())
                    }
                    _ => (false, &[][..]),
                };
                let added =
                    (instance.as_ref()).is_some_and(|i| i.added.iter().any(|a| a == component));
                let prefab = instance.as_ref().map_or("", |instance| &instance.prefab);
                let title = match has_overrides || added {
                    true => egui::RichText::new(component).strong(),
                    false => egui::RichText::new(component),
                };
                let header = egui::CollapsingHeader::new(title)
                    .id_salt(component)
                    .default_open(true);
                let place = egui::Rect::from_min_size(
                    ui.cursor().min,
                    egui::vec2(width, ui.available_height()),
                );
                let header = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(place), |ui| {
                        header.show(ui, |ui| {
                            let value = match &value {
                                Ok(value) => value,
                                Err(error) => {
                                    ui.label(format!("Can't read `{component}`: {error}"));
                                    return;
                                }
                            };
                            let mut fields = Fields {
                                world,
                                types,
                                entity: id,
                                component,
                                refusals: &self.refusals,
                                edits: &mut pass.sets,
                                angle: &mut pass.angle,
                                waiting: &pending.waiting,
                                overridden,
                                prefab,
                                operations: &mut pass.operations,
                            };
                            let (ty, meta) = (Type::Named(index), Meta::default());
                            let slot = Slot {
                                ty: &ty,
                                meta: &meta,
                                default: None,
                            };
                            if let Some(value) = fields.value(ui, slot, value, "", false) {
                                fields.edit("", value);
                            }
                            fields.refusal(ui, &ty, "");
                        })
                    })
                    .inner
                    .header_response;
                if component != PARENT {
                    let copied = self.copied.as_ref();
                    let paste = copied.filter(|(of, _)| of == component).map(|(_, pasted)| {
                        let has = |pick: &EntityId| {
                            world.alive(*pick) == Some(true)
                                && world.components(*pick).contains(&component)
                        };
                        (pasted, self.picks().filter(has).collect())
                    });
                    let menued = Menued {
                        id,
                        component,
                        reverts: has_overrides,
                        value: value.as_deref().ok(),
                        paste,
                    };
                    component_menu(ui, header.rect, menued, pass);
                }
                let said = match (added, has_overrides) {
                    (true, _) => Some(format!("Added to this instance: {prefab} gives it none")),
                    (false, true) => Some(format!(
                        "Differs from {prefab}: its menu reverts it whole, a field's context menu \
                         that field"
                    )),
                    (false, false) => None,
                };
                if said.is_some() {
                    mark(ui, header.rect);
                }
                let doc = &types.info(index).doc;
                match (said, doc.is_empty()) {
                    (Some(said), true) => {
                        header.on_hover_text(said);
                    }
                    (Some(said), false) => {
                        header.on_hover_text(format!("{said}\n\n{doc}"));
                    }
                    (None, false) => {
                        header.on_hover_text(doc.as_ref());
                    }
                    (None, true) => {}
                }
            }
            self.add_menu(world, ui, id, pending, &mut pass.operations);
        });
    }

    /// Draws the Add Component menu below `id`'s components.
    ///
    /// It lists the types `id` can be given, in registration order, each with its doc on hover. It
    /// doesn't list:
    ///
    /// - the types it has;
    /// - a parent, because the world gives it;
    /// - types opaque as a whole (handles, which code makes);
    /// - types with an add `pending`.
    ///
    /// A type whose default an add would refuse shows disabled, saying why on hover. Defaults are
    /// made only while the menu is open. The add chosen goes in `operations`.
    fn add_menu(
        &self,
        world: &dyn Inspected,
        ui: &mut egui::Ui,
        id: EntityId,
        pending: &Pending,
        operations: &mut Vec<Command>,
    ) {
        let config = egui::menu::MenuConfig::new().style(crate::menu_style);
        let button = egui::menu::MenuButton::new("Add Component").config(config);
        button.ui(ui, |ui| {
            let types = world.types();
            let own = world.components(id);
            for name in world.component_types() {
                let info = types.find(name).map(|index| types.info(index));
                let opaque = info.is_some_and(|info| matches!(info.shape, Shape::Opaque));
                let adding = pending.change(id, name) == Some(true);
                if name == PARENT || own.contains(&name) || opaque || adding {
                    continue;
                }
                let item = egui::Button::new(name);
                match world.default_of(name) {
                    Ok(default) => {
                        let mut item = ui.add(item);
                        let doc = info.map_or("", |info| info.doc.as_ref());
                        if !doc.is_empty() {
                            item = item.on_hover_text(doc);
                        }
                        if item.clicked() {
                            operations.push(Command::Add(id, name.to_owned(), default));
                        }
                    }
                    Err(error) => {
                        let item = ui.add_enabled(false, item);
                        item.on_disabled_hover_text(error);
                    }
                }
            }
        });
    }
    /// Keeps `message`, why a set of `path` of the picked entity's `component` was refused.
    ///
    /// The message shows beside the field. If `world` says the entity lacks the component, the
    /// field isn't drawn, so the message shows above the components. A link's set may be of a
    /// component the entity lacks.
    fn refuse(
        &mut self,
        world: &dyn Inspected,
        id: EntityId,
        component: String,
        path: String,
        message: String,
    ) {
        if world.components(id).contains(&component.as_str()) {
            self.refusals.push(Refusal {
                component,
                path,
                message,
            });
        } else {
            self.not_done = Some(message);
        }
    }
}

/// The forced step a refusal of `step` with code `code` offers.
///
/// Only a refusal for another author's later set offers one.
fn forcing(step: Step, code: &str) -> Option<Step> {
    if code != gg_world::codes::OPS_OVERWRITES {
        return None;
    }
    match step {
        Step::Undo | Step::ForceUndo => Some(Step::ForceUndo),
        Step::Redo | Step::ForceRedo => Some(Step::ForceRedo),
    }
}

/// [`Parent`](crate::Parent)'s name.
///
/// The world gives an entity a parent as it's made a child, so the Inspector neither adds nor
/// removes one.
const PARENT: &str = "Parent";

/// The radius of the three dots across a component's menu button, and their spacing.
///
/// They are about Inter's ellipsis dots at egui's 13 points of button text.
const DOT: f32 = 1.0;
const DOTS_APART: f32 = 4.0;

/// What a component's menu acts on.
struct Menued<'a> {
    id: EntityId,
    component: &'a str,
    /// Whether it differs from the entity's prefab's.
    reverts: bool,
    /// Its value, if it reads, for Copy Component.
    value: Option<&'a Value>,
    /// The value copied, while it's of this component's type, and the picked entities with the
    /// component, which Paste Component Values sets it on.
    paste: Option<(&'a Value, Vec<EntityId>)>,
}

/// Draws the menu of a component, as `menued` says, at the right end of its `header`'s row.
///
/// - Revert to Prefab resets it whole, if it differs from the entity's prefab's.
/// - Copy Component keeps its value, while it reads.
/// - Paste Component Values sets the value copied on every picked entity with the component, as
///   one edit. It's on while the value copied is of the component's type.
/// - Remove Component removes it.
///
/// The value copied goes in `pass`, like the operation chosen.
///
/// A framed header is as wide as `ui`. The menu is made after it, so it covers the header's end
/// and takes the clicks there. The menu is in a child of `ui`, leaving the cursor where the
/// header's body left it.
fn component_menu(ui: &mut egui::Ui, header: egui::Rect, menued: Menued<'_>, pass: &mut Pass) {
    let Menued {
        id,
        component,
        reverts,
        value,
        paste,
    } = menued;
    let size = egui::Vec2::splat(ui.spacing().interact_size.y);
    // `ui`'s end, not the header's: an unframed header ends at its name.
    let at = egui::pos2(shown_right(ui) - size.x, header.top());
    // Laid out from its right, so the button ends there.
    let child = egui::UiBuilder::new()
        .id_salt(("component menu", component))
        .max_rect(egui::Rect::from_min_size(at, size))
        .layout(egui::Layout::right_to_left(egui::Align::Center));
    let mut menu = ui.new_child(child);
    // Three dots across the middle in the lit text color, centered both ways. A font's ellipsis
    // sits on its baseline, ~4 points below the row's middle. Neither Inter nor egui's
    // proportional fonts have the midline `⋯`.
    let dots = egui::Atom::paint(
        egui::vec2(2.0 * (DOT + DOTS_APART), 2.0 * DOT),
        |ui, args| {
            for step in [-1.0, 0.0, 1.0] {
                let middle = args.rect.center() + egui::vec2(step * DOTS_APART, 0.0);
                ui.painter()
                    .circle_filled(middle, DOT, args.fallback_text_color);
            }
        },
    );
    let button = egui::Button::new(dots).min_size(size);
    let config = egui::menu::MenuConfig::new().style(crate::menu_style);
    let button = egui::menu::MenuButton::from_button(button).config(config);
    button.ui(&mut menu, |ui| {
        if reverts && ui.button("Revert to Prefab").clicked() {
            let (component, path) = (component.to_owned(), String::new());
            pass.operations.push(Command::Revert(id, component, path));
        }
        let copy = ui.add_enabled(value.is_some(), egui::Button::new("Copy Component"));
        if let Some(value) = value.filter(|_| copy.clicked()) {
            pass.copied = Some((component.to_owned(), value.clone()));
        }
        let pastes = paste.is_some();
        let pasting = ui.add_enabled(pastes, egui::Button::new("Paste Component Values"));
        let pasting = pasting.on_disabled_hover_text("Copy a component of this type first");
        if let Some((value, ids)) = paste.filter(|_| pasting.clicked()) {
            let component = component.to_owned();
            pass.operations
                .push(Command::Paste(ids, component, value.clone()));
        }
        if ui.button("Remove Component").clicked() {
            pass.operations
                .push(Command::Remove(id, component.to_owned()));
        }
    });
}

/// Says which instance of a prefab `id` is of, as `instance` has it.
///
/// It names:
///
/// - An outermost instance's root: by its prefab, with Unlink, whose operation goes in
///   `operations`.
/// - A root of an instance inside another's prefab: by its prefab and the outer instance's. Only
///   an unlink of the outer takes it.
/// - An entity an instance's prefab gives: by that instance's prefab and root.
fn instance_line(
    world: &dyn Inspected,
    ui: &mut egui::Ui,
    id: EntityId,
    instance: &gg_api::Instanced,
    operations: &mut Vec<Command>,
) {
    let root = instance
        .root
        .parse::<EntityId>()
        .ok()
        .filter(|&root| root != id);
    let outer = root.map(|root| match world.name(root) {
        Some(name) => format!("{} whose root is {name}, entity {root}", instance.prefab),
        None => format!("{} whose root is entity {root}", instance.prefab),
    });
    ui.horizontal_wrapped(|ui| match (&instance.link, outer) {
        (Some(link), None) => {
            ui.label(format!("Instance of {link}"));
            let unlink = ui.button("Unlink").on_hover_text(
                "Makes the instance's entities its own, under their IDs: they follow the prefab's \
                 file no more",
            );
            if unlink.clicked() {
                operations.push(Command::Unlink(id));
            }
        }
        (Some(link), Some(outer)) => {
            ui.label(format!("Instance of {link}, in the instance of {outer}"));
        }
        (None, outer) => {
            let outer = outer.unwrap_or_else(|| instance.prefab.clone());
            ui.label(format!("Of the instance of {outer}"));
        }
    });
}

/// Marks a field's label or component's header at `rect` with a bar of the selection's color.
///
/// The mark says the field or component differs from the prefab's, or is a component the prefab
/// doesn't give. The bar runs along the left edge, like Unity's Inspector marks overrides. It sits
/// just left of `rect`, or over its edge where that's cut off, as a header's is (panel-wide).
pub(super) fn mark(ui: &egui::Ui, rect: egui::Rect) {
    let left = (rect.left() - 4.0).max(ui.clip_rect().left());
    let bar = egui::Rect::from_min_max(
        egui::pos2(left, rect.top()),
        egui::pos2(left + 2.0, rect.bottom()),
    );
    ui.painter()
        .rect_filled(bar, 0.0, ui.visuals().selection.bg_fill);
}

/// Where what `ui` shows ends on the right.
///
/// That is `ui`'s end, but no further than where it's cut off. Rows wider than the panel widen
/// `ui`, as a narrow Inspector's axes do. It also stops short of the strip where a scroll bar
/// floats over the contents and takes the clicks.
fn shown_right(ui: &egui::Ui) -> f32 {
    let scroll = &ui.spacing().scroll;
    let bar = scroll.bar_width + scroll.bar_outer_margin;
    ui.max_rect().right().min(ui.clip_rect().right()) - bar
}

/// The longest string rendered inline before truncating to a preview in the Inspector and Entities
/// panels, in UTF-8 bytes.
pub(super) const MAX_INLINE_STRING: usize = 256;

/// Truncates `text` to at most `max_bytes` bytes on a UTF-8 character boundary, appending `…` when
/// truncated.
pub(super) fn preview_string(text: &str, max_bytes: usize) -> Cow<'_, str> {
    if text.len() <= max_bytes {
        return Cow::Borrowed(text);
    }
    let cut = text.floor_char_boundary(max_bytes);
    Cow::Owned(format!("{}…", &text[..cut]))
}

/// `id`'s children by ID, as "Children: 5f3a9c0e12b47d68, 0c41b2e79d6a3f15".
///
/// Lists the first 16, then how many more there are. `None` if it has none.
fn children(world: &dyn Inspected, id: EntityId) -> Option<String> {
    let mut children = world.children(id).peekable();
    children.peek()?;
    let shown: Vec<String> = children
        .by_ref()
        .take(16)
        .map(|child| child.to_string())
        .collect();
    let mut line = format!("Children: {}", shown.join(", "));
    let more = children.count();
    if more > 0 {
        line += &format!(" and {more} more");
    }
    Some(line)
}
