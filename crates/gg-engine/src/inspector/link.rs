//! The Inspector's link, and the fields it may set.
//!
//! Through the link, another layer picks and edits like the panels do.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::fields::AXES;
use super::{Edit, Placement};
use crate::EntityId;
use crate::math::DVec3;
use crate::reflect::{Ident, Shape, Type, Types, Value};

/// A link to an [`Inspector`], from [`Inspector::link`].
///
/// Another layer, such as a tool's handles in the game's view, picks and edits through it like
/// the panels do.
///
/// - Its sets, creates and deletes are the Inspector's edits. The run applies them between ticks,
///   and a recording keeps them. The Edit menu undoes and redoes them.
/// - A layer tells the Inspector of the app's state: whether it has the Inspector's keys, where
///   new roots go, and whether a copy plays.
/// - A gesture is the link's sets from the first to its [seal](Self::seal), of any fields and
///   entities. It is one edit.
///
/// A layer keeps it, cloned, on the main thread.
///
/// Values are those of the world the Inspector shows. A remote Inspector's values hold an entity
/// by ID, and a texture, model or font by name or file path. Each is a [`Value::String`] the game
/// reads.
///
/// [`Inspector`]: super::Inspector
/// [`Inspector::link`]: super::Inspector::link
#[derive(Clone)]
pub struct InspectorLink(pub(super) Rc<RefCell<Linked>>);

/// What an Inspector shares with its links.
#[derive(Default)]
pub(super) struct Linked {
    /// The pick asked for since the Inspector's last pass.
    pub(super) pick: Option<Picking>,
    /// The sets, creates and seals made since the last pass, in order.
    ///
    /// A set is the latest of its field since the seal before it. It sits where that latest set
    /// came.
    pub(super) pending: Vec<Linking>,
    /// Whether sets made through the link wait for the run to apply them.
    pub(super) queued: bool,
    /// Whether a remote Inspector, as of its last pass, has edits unsent or unanswered.
    pub(super) unanswered: bool,
    /// The active entity, and every entity picked in order with the active one last.
    ///
    /// Both are as of the last pass or tick.
    pub(super) picked: Option<EntityId>,
    pub(super) picks: Vec<EntityId>,
    /// How many undos and redos the Inspector's passes have asked for.
    pub(super) stepped: u64,
    /// For [`InspectorLink::placed`] and [`InspectorLink::along`], as of a remote Inspector's last
    /// pass.
    pub(super) placed: Option<Placement>,
    pub(super) along: Option<Vec<Placement>>,
    /// The game a remote Inspector shows from its next pass. `Some(None)` leaves the game.
    pub(super) reach: Option<Option<gg_api::Session>>,
    /// The last status's authored scene and fallback guard for edits without a picked entity.
    pub(super) observed: Option<(u64, Option<String>)>,
    /// Why the Inspector shows no game as it leaves one, if the caller said
    /// ([`InspectorLink::unreachable`]).
    pub(super) why: Option<String>,
    /// The assets' paths by ID given since a remote Inspector's last pass
    /// ([`InspectorLink::name_assets`]).
    pub(super) assets: Option<HashMap<String, String>>,
    /// The entity the panels asked to frame since a layer last took it.
    pub(super) frame: Option<EntityId>,
    /// Whether a layer has taken the panels' frames. If so, the panels offer to frame.
    pub(super) frames: bool,
    /// Whether another layer has the Inspector's keys, as it last said
    /// ([`InspectorLink::leave_keys`]).
    pub(super) keys_left: bool,
    /// Where the panels' creates put a new root, as a layer last said
    /// ([`InspectorLink::create_at`]). `None` is the origin.
    pub(super) create_at: Option<DVec3>,
    /// How edits go while a copy plays, as a layer last said ([`InspectorLink::playing`]).
    pub(super) play: Play,
    /// The component a layer last asked for ([`InspectorLink::component`]), and the active pick's
    /// value of it as of a remote Inspector's last pass.
    pub(super) wanted: Option<String>,
    pub(super) component: Option<(EntityId, Value)>,
}

/// How the Inspector's edits go while a copy of the world plays in its place
/// ([`InspectorLink::playing`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Play {
    /// No copy plays, or no layer said one does.
    #[default]
    Stopped,
    /// A copy plays, and edits pass through to the world as edited, so a stop keeps them.
    Kept,
    /// A copy plays, and edits change only the copy, like the tool API's `apply` with `play`. A
    /// stop drops them.
    CopyOnly,
}

/// A pick asked for through a link.
pub(super) enum Picking {
    /// Picks only these entities, in this order, the last one active. None unpicks.
    Only(Vec<EntityId>),
    /// Adds this entity as the active one, or takes it out if it's picked.
    Toggle(EntityId),
}

/// A set, a create or a seal made through a link.
pub(super) enum Linking {
    /// Sets a field of the entity with this ID.
    Set(EntityId, Edit),
    /// Creates a root with these components, each a type's name and its whole value.
    Create(Vec<(Ident, Value)>),
    /// Deletes the picked entities, as the Entity menu's Delete does.
    Delete,
    /// Ends the link's gesture.
    Seal,
}

impl InspectorLink {
    /// The active entity, which the Inspector panel shows, as of the last pass or tick.
    ///
    /// An entity despawned since stays picked, for an undo to bring it back.
    pub fn picked(&self) -> Option<EntityId> {
        self.0.borrow().picked
    }

    /// Every entity picked, in pick order, with the active one ([`picked`](Self::picked)) last.
    pub fn picks(&self) -> Vec<EntityId> {
        self.0.borrow().picks.clone()
    }

    /// Has the Inspector pick only `id` as its next pass starts.
    ///
    /// The pick comes before the panels, shown or not. It opens the rows above `id` like the Find
    /// field does.
    ///
    /// - `None`, or an ID no living entity has then, unpicks.
    /// - A remote Inspector can't know of an entity its game just made. So it picks any ID a read
    ///   hasn't found gone, and shows the entity despawned if its next read finds none.
    /// - A later pick in the frame replaces it.
    /// - A world cleared, replaced or restored before then drops it
    ///   ([`World::serial`](crate::World::serial)).
    pub fn pick(&self, id: Option<EntityId>) {
        self.0.borrow_mut().pick = Some(Picking::Only(id.into_iter().collect()));
    }

    /// Like [`pick`](Self::pick), for `ids` in order, with the last one active.
    ///
    /// IDs no living entity has are left out. If none are left, it unpicks.
    pub fn pick_all(&self, ids: &[EntityId]) {
        self.0.borrow_mut().pick = Some(Picking::Only(ids.to_vec()));
    }

    /// Has the Inspector add `id` as the active one, or remove it if picked, as its next pass
    /// starts.
    ///
    /// This works like a Ctrl+click on an Entities row.
    ///
    /// Removing the active one makes the one picked before it active. An ID no living entity has
    /// changes nothing. Like [`pick`](Self::pick), it replaces an earlier pick in the frame.
    pub fn toggle(&self, id: EntityId) {
        self.0.borrow_mut().pick = Some(Picking::Toggle(id));
    }

    /// Sets field `path` of `entity`'s `component` to `value`.
    ///
    /// The set applies when the run next applies the Inspector's edits, between ticks. The set
    /// joins the link's gesture, which [`seal`](Self::seal) ends, so the Edit menu undoes a drag in
    /// one step.
    ///
    /// - The gesture's first set ends a panel edit going on. Panel presses and releases don't end
    ///   the link's gesture. Panel sets, operations, undos and redos do.
    /// - Between two passes only the latest value of each field is kept. So a mouse reporting a
    ///   thousand moves a second doesn't set a thousand. A vector set whole and one of its
    ///   components keep their order.
    /// - Until the set applies, the Inspector panel draws the field as the set will make it.
    /// - A refusal shows and is logged like the panels' refusals. A refusal for a component
    ///   `entity` lacks shows above its components.
    ///
    /// `path` is one of:
    ///
    /// - a field of the component's own other than a struct, such as `translation`, or a list
    ///   such as a tile map's `tiles`, set whole;
    /// - a component of such a vector, such as `translation.x`.
    ///
    /// It is never the whole component, nor inside a field of another kind. A debug build panics
    /// on such a path. It checks the path as it's set, and the field's type as the next pass takes
    /// it.
    pub fn set(&self, entity: EntityId, component: &str, path: &str, value: Value) {
        debug_assert!(
            own_field(path),
            "a link sets a field of a component's own, or a component of a vector that's one; \
             got `{path}`"
        );
        let pending = &mut self.0.borrow_mut().pending;
        // The gesture's sets, since the last seal.
        let seal = pending
            .iter()
            .rposition(|linking| matches!(linking, Linking::Seal));
        let gesture = &mut pending[seal.map_or(0, |seal| seal + 1)..];
        let same = gesture.iter().position(|linking| {
            matches!(linking, Linking::Set(id, edit)
                if *id == entity && edit.component == component && edit.path == path)
        });
        match same {
            Some(i) => {
                gesture[i..].rotate_left(1);
                if let Some(Linking::Set(_, edit)) = gesture.last_mut() {
                    edit.value = value;
                }
            }
            None => pending.push(Linking::Set(
                entity,
                Edit {
                    component: component.to_owned(),
                    path: path.to_owned(),
                    value,
                },
            )),
        }
    }

    /// Creates a root with `components`, each a type's name and whole value.
    ///
    /// This works like the Entity menu's Create Empty. The create applies when the run next applies
    /// the Inspector's edits, after the link's earlier sets and seals.
    ///
    /// It ends the link's gesture and is one undo. The Inspector picks the new entity unless the
    /// pick changes first. A refusal shows above the components and is logged.
    pub fn create(&self, components: Vec<(Ident, Value)>) {
        let pending = &mut self.0.borrow_mut().pending;
        pending.push(Linking::Create(components));
    }

    /// Deletes the picked entities and their descendants as one edit, like the Entity menu's
    /// Delete.
    ///
    /// The delete applies when the run next applies the Inspector's edits, after the link's
    /// earlier sets and seals. It acts on the entities picked as the Inspector's next pass starts.
    /// It ends the link's gesture and is one undo. With nothing picked alive, it does nothing.
    pub fn delete(&self) {
        self.0.borrow_mut().pending.push(Linking::Delete);
    }

    /// Has the Inspector leave its keys to another layer while `left`, as a frame's UI starts.
    ///
    /// While left, its Undo, Redo and Duplicate keys do nothing, in any panel. An editor leaves
    /// them while its view hands the keys to a game in Play, so a game's Ctrl+D stays the game's.
    /// The Inspector's menus still work. It holds until called again.
    pub fn leave_keys(&self, left: bool) {
        self.0.borrow_mut().keys_left = left;
    }

    /// Has the panels' creates put a new root at `at`, in the world, from their next pass.
    ///
    /// An editor gives where its camera looks, so a new entity shows in its view. `None` puts new
    /// roots at the origin. A child goes where its parent is, either way. It holds until called
    /// again.
    pub fn create_at(&self, at: Option<DVec3>) {
        self.0.borrow_mut().create_at = at;
    }

    /// Tells the Inspector whether a copy plays and how edits go meanwhile, from its next pass.
    ///
    /// The Inspector panel says how edits go while a copy plays. A remote Inspector sends its
    /// edits as `play` says. It holds until called again.
    pub fn playing(&self, play: Play) {
        self.0.borrow_mut().play = play;
    }

    /// Has a remote Inspector ([`Inspector::remote`](super::Inspector::remote)) show the world of
    /// `session`'s game from its next pass.
    ///
    /// The Inspector connects as the game serves. `None` shows no game. The Inspector's pick and
    /// open rows stay, because entity IDs outlive a game's restarts. What it knew of the game goes.
    /// Another Inspector ignores this call.
    pub fn reach(&self, session: Option<gg_api::Session>) {
        let mut linked = self.0.borrow_mut();
        (linked.reach, linked.why) = (Some(session), None);
        linked.observed = None;
    }

    /// Tells a remote Inspector which scene the game's last status saw.
    ///
    /// Reopening even the same file invalidates the old pick and edits. Playing a copy keeps
    /// the pick. A field edit uses the revision that came with the value the Inspector showed.
    pub fn observe(&self, observation: &gg_api::Observation) {
        let guard = observation.guarded.then(|| observation.revision.clone());
        self.0.borrow_mut().observed = Some((observation.scene_generation, guard));
    }

    /// Like [`reach`](Self::reach) with no game, with the panels saying `why`.
    ///
    /// The panels say `why` where the world would show, such as that no project is open. They
    /// don't say that they wait for a game.
    pub fn unreachable(&self, why: &str) {
        let mut linked = self.0.borrow_mut();
        (linked.reach, linked.why) = (Some(None), Some(why.to_owned()));
    }

    /// Has a remote Inspector show assets by their paths, which `paths` gives by ID, from its next
    /// pass.
    ///
    /// An ID and a path are as the tool API's `assets` lists them. The panels show an asset that a
    /// value holds by ID as its path, and any other as the value holds it. The paths replace those
    /// given before, until the Inspector reaches another game. Another Inspector ignores this call,
    /// because it names assets by its own world.
    pub fn name_assets(&self, paths: HashMap<String, String>) {
        self.0.borrow_mut().assets = Some(paths);
    }

    /// Ends the link's gesture, like the end of a drag. The next set begins another edit.
    pub fn seal(&self) {
        let pending = &mut self.0.borrow_mut().pending;
        if !matches!(pending.last(), Some(Linking::Seal)) {
            pending.push(Linking::Seal);
        }
    }

    /// Whether a set made through the link is still waiting.
    ///
    /// A set waits until the run applies or refuses it, or a world cleared, replaced or restored
    /// since drops it. For a remote Inspector, it waits until a read after the game's answer shows
    /// it, or the game refuses it.
    ///
    /// Until then, the caller draws the field as the value set.
    pub fn waiting(&self) -> bool {
        let linked = self.0.borrow();
        let set = |linking: &Linking| matches!(linking, Linking::Set(..));
        linked.queued || linked.pending.iter().any(set)
    }

    /// Whether nothing made through the link or the panels waits for the game.
    ///
    /// A remote Inspector is idle when no set or create was made through the link since its last
    /// pass, and, as of that pass, no edit is unsent or unanswered while connected. So a request
    /// another connection sends from then on reaches the game after all of them, as a save must.
    /// Unlike [`waiting`](Self::waiting), it doesn't wait for a read to show the answer.
    ///
    /// The local Inspector has nothing unanswered, because the run applies its edits before it
    /// answers any request. Only a set or create awaiting its next pass makes it not idle.
    pub fn idle(&self) -> bool {
        let linked = self.0.borrow();
        let edit = |linking: &Linking| !matches!(linking, Linking::Seal);
        !linked.unanswered && !linked.pending.iter().any(edit)
    }

    /// Where the picked entity is, for a remote Inspector, by the game's last read of it as of the
    /// last pass.
    ///
    /// `None`:
    ///
    /// - from a change of pick until a read of the new one comes (never the old one's place);
    /// - for an entity with no transform, or whose read gave no finite place;
    /// - for the local Inspector, whose layer reads the app's own world.
    pub fn placed(&self) -> Option<Placement> {
        let linked = self.0.borrow();
        linked
            .placed
            .filter(|placed| linked.picked == Some(placed.id))
    }

    /// Where the picked entities are that a drag of a tool's handles moves, turns or scales.
    ///
    /// This is for a remote Inspector, as of its last pass. It holds each picked entity with a
    /// transform and no picked ancestor.
    ///
    /// Each is as the game's last read gave it, plus the link's sets that read doesn't show yet,
    /// like [`placed`](Self::placed).
    ///
    /// `None` until a read of each has come since it was picked, while the active one isn't
    /// placed, and for the local Inspector.
    pub fn along(&self) -> Option<Vec<Placement>> {
        self.placed()?;
        self.0.borrow().along.clone()
    }

    /// The active pick's component `name`, for a remote Inspector, by the game's last read of it as
    /// of the last pass.
    ///
    /// It shows the sets of the component's own fields that the read doesn't show yet, as made
    /// through the link or the panels. A set of a part of a field, such as `tiles.3`, shows only
    /// once a read after it comes.
    ///
    /// The call asks the passes to come for `name`. So it gives `None` until the pass after the
    /// first call for `name`. It gives `None` also while the pick lacks the component, and for the
    /// local Inspector.
    pub fn component(&self, name: &str) -> Option<Value> {
        let linked = &mut *self.0.borrow_mut();
        if linked.wanted.as_deref() != Some(name) {
            linked.wanted = Some(name.to_owned());
            linked.component = None;
        }
        let (id, value) = linked.component.as_ref()?;
        (linked.picked == Some(*id)).then(|| value.clone())
    }

    /// Has [`component`](Self::component) give `value` while `id` is the active pick, until the
    /// next pass. For tests.
    #[doc(hidden)]
    pub fn read_component(&self, id: EntityId, name: &str, value: Value) {
        let linked = &mut *self.0.borrow_mut();
        linked.picked = Some(id);
        linked.wanted = Some(name.to_owned());
        linked.component = Some((id, value));
    }

    /// Takes the entity the Entities panel asked to frame in the view since the last call.
    ///
    /// The panel asks by:
    ///
    /// - a double click on the entity's row, or the row's Frame in View. Each picks only that
    ///   entity, unless its row is among several picked.
    /// - F while the panel has the keys, which frames the active one.
    ///
    /// A layer frames every entity picked, once the active one is placed. The panel offers Frame in
    /// View only once a layer has called this, so an app with no view doesn't.
    pub fn framed(&self) -> Option<EntityId> {
        let linked = &mut *self.0.borrow_mut();
        linked.frames = true;
        linked.frame.take()
    }

    /// How many undos and redos the Inspector's passes have asked for, by its Edit menu or keys.
    ///
    /// Each ends an edit going on, so a drag that sees this change ends too.
    pub fn stepped(&self) -> u64 {
        self.0.borrow().stepped
    }

    /// The sets (ID, component, path, value) and seals (`None`) since the last pass, in order.
    ///
    /// [`creates`](Self::creates) gives the creates, [`deletes`](Self::deletes) the deletes. For
    /// tests.
    #[doc(hidden)]
    pub fn pending(&self) -> Vec<Option<(EntityId, String, String, Value)>> {
        let linked = self.0.borrow();
        let pending = linked.pending.iter().filter_map(|linking| match linking {
            Linking::Set(id, edit) => Some(Some((
                *id,
                edit.component.clone(),
                edit.path.clone(),
                edit.value.clone(),
            ))),
            Linking::Create(_) | Linking::Delete => None,
            Linking::Seal => Some(None),
        });
        pending.collect()
    }

    /// How many deletes were asked since the last pass. For tests.
    #[doc(hidden)]
    pub fn deletes(&self) -> usize {
        let linked = self.0.borrow();
        let deletes = linked.pending.iter();
        deletes
            .filter(|linking| matches!(linking, Linking::Delete))
            .count()
    }

    /// The creates since the last pass, in order, each as its components. For tests.
    #[doc(hidden)]
    pub fn creates(&self) -> Vec<Vec<(Ident, Value)>> {
        let linked = self.0.borrow();
        let creates = linked.pending.iter().filter_map(|linking| match linking {
            Linking::Create(components) => Some(components.clone()),
            _ => None,
        });
        creates.collect()
    }
}

/// Whether `path`'s text is a non-empty dot-separated field path without list indexing.
fn own_field(path: &str) -> bool {
    !path.is_empty() && !path.contains('[') && path.split('.').all(|segment| !segment.is_empty())
}

/// Whether a link's `edit` sets what a link may, as `types` describe its component.
///
/// Accepts:
/// - a field of the component's own other than a whole struct (scalars, lists, vectors,
///   quaternions, options, enums);
/// - an axis of a vector (`.x`..`.w`) or Euler angle of a quaternion (`.x`, `.y`, `.z`);
/// - an inner field path through `Option` or an active `Enum` variant (`<Variant>.<field>`),
///   never a bare `<Variant>` or a whole struct.
pub(super) fn links_field(types: &Types, edit: &Edit) -> bool {
    if !own_field(&edit.path) {
        return false;
    }
    let Some(index) = types.find(&edit.component) else {
        return false;
    };
    let mut ty = &Type::Named(index);
    let mut segments = edit.path.split('.').peekable();
    loop {
        while let Type::Option(inner) = ty {
            if segments.peek().is_none() {
                return true;
            }
            ty = inner;
        }
        let Some(seg) = segments.next() else {
            return match ty {
                Type::Named(idx) => !matches!(types.info(*idx).shape, Shape::Struct { .. }),
                _ => true,
            };
        };
        match ty {
            Type::Named(idx) => match &types.info(*idx).shape {
                Shape::Struct { fields, .. } => {
                    let Some(field) = fields.iter().find(|field| field.name == seg) else {
                        return false;
                    };
                    ty = &field.ty;
                }
                Shape::Enum(variants) => {
                    let Some(variant) = variants.iter().find(|v| v.name == seg) else {
                        return false;
                    };
                    let Some(field_seg) = segments.next() else {
                        // Bare enum variant name without a field is refused.
                        return false;
                    };
                    let Some(field) = variant.fields.iter().find(|f| f.name == field_seg) else {
                        return false;
                    };
                    ty = &field.ty;
                }
                Shape::Opaque => return false,
            },
            Type::Vec2 => return segments.next().is_none() && matches!(seg, "x" | "y"),
            Type::Vec3 | Type::DVec3 | Type::Quat => {
                return segments.next().is_none() && matches!(seg, "x" | "y" | "z");
            }
            Type::Vec4 => {
                return segments.next().is_none() && AXES.iter().any(|&(named, ..)| named == seg);
            }
            _ => return false,
        }
    }
}
