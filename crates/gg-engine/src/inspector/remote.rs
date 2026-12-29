//! A remote Inspector's world: a game's world in another process, as the tool API gives it.
//!
//! The panels show it like their own world, and edit it through the API as the game's client.
//!
//! One connection, on a thread of its own, carries one request at a time, each answered in turn.
//! So a read after an edit's answer shows the edit. Requests go in this order:
//!
//! 1. The types: first, once, and again if a type not described comes. Values are read and
//!    written by them.
//! 2. Edits. A due read of the picked entity goes between two of them, as during a drag. The sets
//!    of one field of several entities in a gesture go in one apply.
//! 3. User-triggered remote Find queries and ancestor reveals.
//! 4. The active pick, every 50 ms.
//! 5. The others picked, every 250 ms, and copies awaiting parent metadata.
//! 6. An O(1) revision probe (`entities { skip: 0, take: 0, since }`), every 250 ms, followed
//!    only on change or viewport move by visible slices (roots, filtered rows, expanded parents).
//! 7. The client's edits in words, for the Edit menu, after each edit and each revision change.
//!
//! Sets, adds, removes, reverts, and speculative undos/redos wait, drawn ahead as they will be,
//! until an `entity` answer after their own shows them, or are stripped immediately on refusal.

pub(super) use imp::Remote;

mod imp {
    use std::borrow::Cow;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::hash::{BuildHasher, RandomState};
    use std::mem;
    use std::ops::Range;
    use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
    use std::thread;
    use std::time::{Duration, Instant};

    use gg_api::{Client, Failure, Session};
    use gg_core::math::{self, DAffine3, DMat4, DVec3, Vec3};
    use serde::Deserialize;
    use serde_json::{Map, Value as JsonValue, json};
    use tracing::field::display;
    use tracing::{info, warn};

    use super::super::commands::Command;
    use super::super::entities::{EntitiesView, FindRequest, WINDOW};
    use super::super::inspected::{Inspected, Pending, Reverting};
    use super::super::link::{Linking, Picking, Play};
    use super::super::{Edit, Gesture, Inspector, Pass, Placement, Step, field_set, forcing};
    use crate::api::json::{self, Remote as Names};
    use crate::ecs::{Angle, GlobalTransform};
    use crate::reflect::{Reflect, Type, Types, Value};
    use crate::{EntityId, Name, Transform};

    /// How long the connection waits to connect.
    ///
    /// It waits for each answer as long as it takes. A script stopped in the game holds answers
    /// while debugged, and `gg run` ends a game that hangs, closing the connection.
    const CONNECT: Duration = Duration::from_secs(10);

    /// How often the picked entity and the revision probe are read again.
    pub(super) const ENTITY_EVERY: Duration = Duration::from_millis(50);
    pub(super) const LIST_EVERY: Duration = Duration::from_millis(250);

    /// The most entities a single `entities` page asks for.
    pub(super) const PAGE: usize = 10_000;

    /// Page size when paginating an expanded parent's direct children.
    const CHILDREN_PAGE: usize = 512;

    /// Maximum entries kept on each shadow undo/redo stack for speculative drawing.
    const SHADOW_CAP: usize = 128;

    /// Soft ceiling on `TreeCache::nodes` when scrolling without world revisions.
    const MAX_CACHED_NODES: usize = 4096;

    /// Maximum distinct prefab instance entities and total cached baseline entries.
    const PREFAB_BASELINE_ENTITIES_CAP: usize = 64;
    const PREFAB_BASELINES_CAP: usize = 2048;

    /// A game's world, as the tool API gives it, with what's been asked of it.
    pub(in super::super) struct Remote {
        /// The client it is to the game, the author of its edits.
        client: String,
        connection: Option<Connection>,
        /// The tool API protocol revision the connected game speaks, if known.
        protocol: Option<u32>,
        /// Why the world isn't shown (`None` once connected).
        ///
        /// `troubles` holds why the last read of each [`Of`] kind failed, until one of that kind
        /// doesn't.
        state: Option<String>,
        troubles: [Option<String>; 3],
        /// The scene and revision from the editor's status poll. A picked value has its own.
        scene: Option<u64>,
        status_guard: Option<String>,
        /// A link sets from the last pass, before this pass takes a fresher entity answer.
        link_guard: Option<String>,
        /// The game's types.
        ///
        /// `components` holds its component types in registration order, each with what an add
        /// gives or why it gives nothing. `typed` is true once they're read.
        types: Types,
        components: Vec<(String, Result<Value, String>)>,
        typed: bool,
        /// Lazily populated visible hierarchy and filtered slice cache.
        tree: TreeCache,
        /// The entity-list revision last reported by `Ask::Probe` (0 before read or on old
        /// engines that omit revisions).
        list_revision: u64,
        /// Current visible viewport reported by the Entities panel.
        view: EntitiesView,
        /// Sorted snapshot of currently expanded parent IDs, for deterministic child fetches.
        expanded: Vec<EntityId>,
        /// In-progress multi-page fetch of one expanded parent's children.
        reading_children: Option<ReadingChildren>,
        /// Pending Find request from the Entities panel's Find bar.
        pending_find: Option<FindRequest>,
        /// Pending ancestor-reveal walks (`target`, current `cursor` to query, visited `met`).
        reveal_queue: VecDeque<Reveal>,
        /// The picked entity as the last `entity` answer gave it while picked.
        ///
        /// - `wanted`: the panels' pick as of the last pass. Its answer may not have come.
        /// - `linking`: the link's asked-for picks as of this update.
        picked: Option<(EntityId, Option<Known>)>,
        wanted: Option<EntityId>,
        linking: Vec<EntityId>,
        /// The other picked entities, as of the last pass, each with where it is.
        others: Vec<Other>,
        /// The copies a duplicate of several made (with descendants), and the active pick as
        /// answered.
        ///
        /// Each copy's parent is fetched via `Ask::Entity` if not yet cached, then top-level
        /// copies are picked unless the pick changed first.
        copied: Option<(Vec<EntityId>, Option<EntityId>)>,
        /// The edits to send, in order, and the request waiting for its answer.
        queued: VecDeque<Ask>,
        sent: Option<Ask>,
        /// Whether the last request sent was an edit.
        ///
        /// If so, a due read of the picked entity goes first.
        edited: bool,
        /// When the picked entity and the revision probe were last asked for. `None` asks at once.
        entity_at: Option<Instant>,
        list_at: Option<Instant>,
        /// When the types were last asked for.
        ///
        /// After a failed read, it asks again no sooner than a list.
        types_at: Option<Instant>,
        /// Whether the types, or the client's edits in words, are to be asked for.
        types_due: bool,
        edits_due: bool,
        /// The types' revision last read.
        ///
        /// A probe with another revision (a script's reload) has the types asked for again.
        revision: u64,
        /// Whose gesture goes on, and its number.
        ///
        /// Numbers start from a random draw. So another connection of the client's name (after a
        /// game restart) never continues one.
        open: Option<Open>,
        gestures: u64,
        /// The sets (and speculative undo/redo/revert values) waiting until an `entity` refresh.
        waiting: Vec<Waiting>,
        /// The adds and removes asked for (or speculated), until an `entity` refresh.
        changes: Vec<Changing>,
        /// The prefab reverts asked for (or speculated), until an `entity` refresh.
        reverts: Vec<RevertingItem>,
        made: u64,
        /// Bounded client-side shadow history for drawing Undo/Redo ahead.
        shadow_done: VecDeque<ShadowEntry>,
        shadow_undone: VecDeque<ShadowEntry>,
        /// Whether local shadow pushes/pops/refusals are authoritative over the last `Ask::Edits`
        /// snapshot so emptying a shadow stack clears `undo`/`redo` immediately.
        shadow_authoritative: bool,
        /// Cached un-overridden prefab baseline values `(entity, component, field_or_empty)`.
        prefab_baselines: HashMap<(EntityId, String, String), Value>,
        /// Last seen `(root, prefab, link)` per entity in `prefab_baselines`, to detect relinks.
        prefab_baseline_entities: HashMap<EntityId, (String, String, Option<String>)>,
        /// LRU order of entities cached in `prefab_baselines`.
        prefab_baseline_order: VecDeque<EntityId>,
        /// The edits in words that the client's `undo` and `redo` would step through next.
        undo: Option<String>,
        redo: Option<String>,
        /// Changes when the Inspector reaches another game or scene ([`Placement::generation`]).
        generation: u64,
        /// The assets' paths by ID, as the link last named them
        /// ([`InspectorLink::name_assets`](super::super::InspectorLink::name_assets)).
        paths: HashMap<String, String>,
        /// Whether edits change only the copy that plays, as the link said at the last pass.
        play: bool,
    }

    /// Another author's edit during a drag must interrupt it even if a poll saw the new value.
    struct Open {
        gesture: Gesture,
        /// The one field whose widget makes the panels' gesture ([`field_set`]). `None` for the
        /// link's, which sets any.
        field: Option<(EntityId, String, String)>,
        number: u64,
        guard: Option<String>,
        refused: bool,
    }

    /// The connection to the game: the requests going to its thread, and what the thread hears.
    struct Connection {
        asks: Sender<(String, JsonValue)>,
        heard: Receiver<Heard>,
    }

    /// What the connection's thread hears: it connected (with its protocol revision), or couldn't,
    /// or an answer.
    enum Heard {
        Connected(Option<u32>),
        Failed(Failure),
        Answer(Result<String, Failure>),
    }

    /// The kinds of reads of the game's world.
    #[derive(Clone, Copy)]
    enum Of {
        Types,
        List,
        Entity,
    }

    /// An entity picked beside the active one.
    ///
    /// - `read`: its place by the last `entity` answer while picked. `None` until one comes,
    ///   `Some(None)` for no place (no transform, or gone).
    /// - `asked`: when it was last asked for. `None` asks at once.
    struct Other {
        id: EntityId,
        read: Option<Option<Placement>>,
        guard: Option<String>,
        asked: Option<Instant>,
    }

    /// A set made, by its number, of the field `edit` changes of entity `id`.
    struct Made {
        number: u64,
        id: EntityId,
        edit: Edit,
    }

    /// One in-progress multi-page fetch of `parent`'s direct children.
    struct ReadingChildren {
        parent: EntityId,
        fetch_gen: u64,
        ids: Vec<EntityId>,
        seen: HashSet<EntityId>,
    }

    /// One in-progress upward ancestor-reveal walk.
    struct Reveal {
        cursor: EntityId,
        met: HashSet<EntityId>,
    }

    /// A request, as what's to be done with its answer.
    enum Ask {
        /// An answer still in flight when the game changed scenes.
        Discard,
        Types,
        /// O(1) revision probe: `entities { skip: 0, take: 0, since }`.
        Probe,
        /// Visible slice of root entities: `entities { roots: true, skip, take, children: 1 }`.
        Roots {
            skip: usize,
            take: usize,
        },
        /// Page of direct children of one expanded parent.
        Children {
            parent: EntityId,
            skip: usize,
            take: usize,
        },
        /// Visible slice of component-filtered entities.
        Filtered {
            with: String,
            skip: usize,
            take: usize,
        },
        /// Remote name search (`entities { name, ... }`).
        Find {
            text: String,
            after: Option<EntityId>,
            bad_id_error: String,
        },
        /// Remote ID lookup (`entity { id }`).
        FindId(EntityId),
        /// One step of an iterative ancestor reveal (`entity { id: cursor }`).
        Ancestor(Reveal),
        Entity(EntityId),
        Edits,
        /// A save of this entity as a prefab, which the Entities panel chose.
        SavePrefab(EntityId),
        /// Sets of a gesture, each waiting by number.
        ///
        /// A set is queued singly. It is sent in one apply with the sets queued just after it of
        /// the same field of other entities in the gesture (a drag of several handles).
        ///
        /// `play`, here and in an operation, marks an edit of only the copy that plays
        /// ([`Play::CopyOnly`]).
        Set {
            sets: Vec<Made>,
            gesture: u64,
            play: bool,
            guard: Option<String>,
        },
        /// An operation the menus chose.
        ///
        /// It holds the entity picked then, the parent of the entity it may make, and its change's
        /// number. The parent's rows open as the made entity is picked.
        Operation {
            command: Command,
            picked: Option<EntityId>,
            parent: Option<EntityId>,
            number: u64,
            play: bool,
            guard: Option<String>,
        },
        /// An undo or redo, carrying its overlay tag `number` and popped shadow entry.
        Step {
            step: Step,
            number: u64,
            shadow: Option<ShadowEntry>,
        },
    }

    impl Ask {
        fn edits(&self) -> bool {
            matches!(
                self,
                Self::Set { .. } | Self::Operation { .. } | Self::Step { .. } | Self::SavePrefab(_)
            )
        }
    }

    /// A set made (or speculated), by its number, and whether the game has applied it.
    struct Waiting {
        number: u64,
        id: EntityId,
        edit: Edit,
        applied: bool,
    }

    /// An add, or a remove, of a component, like [`Waiting`] for a set.
    struct Changing {
        number: u64,
        id: EntityId,
        component: String,
        adds: bool,
        applied: bool,
    }

    /// A prefab revert of a component or field, like [`Waiting`] for a set.
    struct RevertingItem {
        number: u64,
        id: EntityId,
        component: String,
        path: String,
        applied: bool,
    }

    /// What a gesture's sets of a field did to it.
    #[derive(Clone)]
    struct Change {
        before: Option<Value>,
        after: Value,
        /// The angle they set, if each set the same one of a rotation's.
        angle: Option<Angle>,
    }

    impl Change {
        /// This with the gesture's next set of the field, `later`, by the rules of the game's log.
        fn joined(&self, later: Self) -> Self {
            let Some(mut angle) = self.angle else {
                let before = self.before.clone();
                return Self {
                    before,
                    angle: None,
                    ..later
                };
            };
            // What turned it between the two sets stays.
            let before = self.before.as_ref();
            let before = before.map(|before| set_back(Some(angle), later.before.as_ref(), before));
            let same = later.angle.filter(|later| later.axis == angle.axis);
            let angle = same.map(|later| {
                angle.join(&later);
                angle
            });
            Self {
                before,
                angle,
                ..later
            }
        }

        /// This once a step has gone over it between the two values.
        fn stepped(&self, before: Value, after: Value) -> Self {
            let mut angle = self.angle;
            if let (Some(angle), &Value::Quat(left)) = (&mut angle, &after) {
                angle.left = left;
            }
            Self {
                before: Some(before),
                after,
                angle,
            }
        }
    }

    /// A gesture's sets of one field.
    #[derive(Clone)]
    struct Sets {
        id: EntityId,
        component: String,
        /// The field's. A set of one of a rotation's angles sets the rotation, as its undo may.
        path: String,
        change: Change,
        /// `change` as of the last set the server accepted (`None` until it accepts one).
        accepted: Option<Change>,
        /// `change` as of each unanswered set, by `op_number`, in issue order.
        pending_sets: Vec<(u64, Change)>,
        /// `change` once the game has done the step going on. The next step puts back what this one
        /// finds, as the game's does.
        stepped: Option<Change>,
    }

    /// One reversible effect tracked on the client shadow undo/redo stack.
    #[derive(Clone)]
    enum ShadowOp {
        Set(Box<Sets>),
        Add {
            id: EntityId,
            component: String,
        },
        Remove {
            id: EntityId,
            component: String,
        },
        Revert {
            id: EntityId,
            component: String,
            path: String,
            before: Option<Value>,
            baseline: Option<Value>,
        },
        Other,
    }

    impl ShadowOp {
        /// A set of the field at `path` that did `change`, unanswered if it has a `number`.
        fn set(
            id: EntityId,
            component: &str,
            path: String,
            change: Change,
            number: Option<u64>,
        ) -> Self {
            let pending_sets = number.map(|number| (number, change.clone()));
            Self::Set(Box::new(Sets {
                id,
                component: component.to_owned(),
                path,
                change,
                accepted: None,
                pending_sets: pending_sets.into_iter().collect(),
                stepped: None,
            }))
        }

        /// Takes back the unanswered set `number`. `None` if it isn't of this op, else whether
        /// another set of the op stands.
        fn take_back(&mut self, number: u64) -> Option<bool> {
            let Self::Set(sets) = self else {
                return None;
            };
            let pending = &mut sets.pending_sets;
            let at = pending.iter().position(|(n, _)| *n == number)?;
            pending.remove(at);
            sets.stepped = None;
            let latest = pending.last().map(|(_, change)| change);
            let Some(stands) = latest.or(sets.accepted.as_ref()) else {
                return Some(false);
            };
            sets.change = stands.clone();
            Some(true)
        }

        /// Takes in that the game did the step going on.
        fn step(&mut self) {
            if let Self::Set(sets) = self
                && let Some(stepped) = sets.stepped.take()
            {
                sets.change = stepped;
            }
        }
    }

    /// One entry on the client shadow undo/redo stack.
    #[derive(Clone)]
    struct ShadowEntry {
        gesture: Option<u64>,
        number: u64,
        label: String,
        ops: Vec<ShadowOp>,
    }

    /// Cached hierarchy metadata for one entity from `entities` or `entity` answers.
    struct CachedNode {
        name: Option<String>,
        parent: Option<EntityId>,
        children: Vec<EntityId>,
        children_loaded: bool,
        children_gen: u64,
        /// `TreeCache::fetch_gen` at which this node was last observed alive from the server.
        seen_gen: u64,
        has_children: bool,
        components: Vec<String>,
    }

    /// One contiguous fetched slice of roots or component-filtered entities.
    #[derive(Default)]
    struct SliceCache {
        total: usize,
        skip: usize,
        ids: Vec<EntityId>,
        fetch_gen: u64,
    }

    impl SliceCache {
        fn covers(&self, fetch_gen: u64, window: &Range<usize>) -> bool {
            if self.fetch_gen != fetch_gen || fetch_gen == 0 {
                return false;
            }
            if self.total == 0 {
                return true;
            }
            let need_start = window.start.min(self.total);
            let need_end = window.end.min(self.total);
            if need_start >= need_end {
                return true;
            }
            self.skip <= need_start && self.skip + self.ids.len() >= need_end
        }

        fn page(&self, rows: Range<usize>) -> Vec<EntityId> {
            if rows.is_empty() || rows.start < self.skip {
                return Vec::new();
            }
            let start = rows.start - self.skip;
            if start >= self.ids.len() {
                return Vec::new();
            }
            let end = rows.end.saturating_sub(self.skip).min(self.ids.len());
            self.ids[start..end].to_vec()
        }
    }

    /// Lazy hierarchy and filtered slice cache, invalidated by `fetch_gen` without clearing
    /// displayed rows while refreshing.
    #[derive(Default)]
    struct TreeCache {
        /// Total living entities in the world (from `Ask::Probe`).
        total: usize,
        /// Whether at least one probe or slice has succeeded since reaching the game.
        read: bool,
        /// Monotonic fetch generation, bumped on every non-unchanged `Ask::Probe`.
        fetch_gen: u64,
        /// Cached metadata per entity ID.
        nodes: HashMap<EntityId, CachedNode>,
        /// IDs confirmed despawned in the current `fetch_gen`.
        dead: HashSet<EntityId>,
        /// Visible root slice (`roots: true`).
        roots: SliceCache,
        /// Root index by ID for roots in the current slice.
        root_at: HashMap<EntityId, usize>,
        /// Component name of `filtered`, if any.
        filtered_with: Option<String>,
        /// Visible filtered slice (`with: Some(...)`).
        filtered: SliceCache,
    }

    impl TreeCache {
        fn upsert_listed(
            &mut self,
            listed: &gg_api::Listed,
            fetch_gen: u64,
            capped: bool,
        ) -> Option<EntityId> {
            let id = listed.id.parse::<EntityId>().ok()?;
            self.dead.remove(&id);
            let parent = listed.parent.as_deref().and_then(|p| p.parse().ok());
            let parsed_children: Vec<EntityId> = listed
                .children
                .iter()
                .filter_map(|child| child.parse().ok())
                .collect();
            let has_children = !parsed_children.is_empty() || listed.children_more > 0;
            // On protocol < 9 (uncapped) OR when `children_more == 0`, the answer holds the full
            // child list already.
            let full_children = !capped || listed.children_more == 0;
            match self.nodes.get_mut(&id) {
                Some(node) => {
                    node.name = listed.name.clone();
                    node.parent = parent;
                    node.seen_gen = fetch_gen;
                    node.has_children = has_children;
                    node.components = listed.components.clone();
                    if full_children {
                        node.children = parsed_children;
                        node.children_loaded = true;
                        node.children_gen = fetch_gen;
                    }
                }
                None => {
                    self.nodes.insert(
                        id,
                        CachedNode {
                            name: listed.name.clone(),
                            parent,
                            children: if full_children {
                                parsed_children
                            } else {
                                Vec::new()
                            },
                            children_loaded: full_children,
                            children_gen: if full_children { fetch_gen } else { 0 },
                            seen_gen: fetch_gen,
                            has_children,
                            components: listed.components.clone(),
                        },
                    );
                }
            }
            Some(id)
        }

        fn upsert_entity(&mut self, entity: &Known, fetch_gen: u64, capped: bool) {
            self.dead.remove(&entity.id);
            let full_children = !capped || entity.children_more == 0;
            match self.nodes.get_mut(&entity.id) {
                Some(node) => {
                    node.name = entity.name.clone();
                    node.parent = entity.parent;
                    node.seen_gen = fetch_gen;
                    node.components = entity.components.clone();
                    if full_children {
                        node.children = entity.children.clone();
                        node.children_loaded = true;
                        node.children_gen = fetch_gen;
                        node.has_children = !entity.children.is_empty();
                    } else {
                        node.has_children = entity.has_children || !node.children.is_empty();
                    }
                }
                None => {
                    self.nodes.insert(
                        entity.id,
                        CachedNode {
                            name: entity.name.clone(),
                            parent: entity.parent,
                            children: if full_children {
                                entity.children.clone()
                            } else {
                                Vec::new()
                            },
                            children_loaded: full_children,
                            children_gen: if full_children { fetch_gen } else { 0 },
                            seen_gen: fetch_gen,
                            has_children: entity.has_children,
                            components: entity.components.clone(),
                        },
                    );
                }
            }
        }
    }

    /// An entity as the game gave it: name, parent, children, component types in registration
    /// order.
    ///
    /// The picked entity also has:
    ///
    /// - values, or why one can't be read;
    /// - its transform's space, if given and finite;
    /// - its bounding sphere, if given;
    /// - for an instance, what differs from its prefab.
    struct Known {
        id: EntityId,
        guard: Option<String>,
        name: Option<String>,
        parent: Option<EntityId>,
        children: Vec<EntityId>,
        children_more: usize,
        has_children: bool,
        components: Vec<String>,
        values: Vec<Result<Value, String>>,
        space: Option<GlobalTransform>,
        bounds: Option<gg_api::Sphere>,
        instance: Option<gg_api::Instanced>,
    }

    /// What `entity` answers. A game of an older engine doesn't give `space`, `bounds`,
    /// `instance`, or `children_more`.
    #[derive(Deserialize)]
    struct Answered {
        observation: Option<gg_api::Observation>,
        name: Option<String>,
        parent: Option<String>,
        children: Vec<String>,
        #[serde(default)]
        children_more: usize,
        components: Map<String, JsonValue>,
        #[serde(default)]
        space: Option<JsonValue>,
        #[serde(default)]
        bounds: Option<gg_api::Sphere>,
        #[serde(default)]
        instance: Option<gg_api::Instanced>,
    }

    impl Remote {
        pub(in super::super) fn new(client: &str) -> Self {
            Self {
                client: client.to_owned(),
                connection: None,
                protocol: None,
                state: Some(NOT_SERVING.to_owned()),
                troubles: Default::default(),
                scene: None,
                status_guard: None,
                link_guard: None,
                types: Types::default(),
                components: Vec::new(),
                typed: false,
                tree: TreeCache::default(),
                list_revision: 0,
                view: EntitiesView {
                    with: None,
                    window: 0..WINDOW,
                },
                expanded: Vec::new(),
                reading_children: None,
                pending_find: None,
                reveal_queue: VecDeque::new(),
                picked: None,
                wanted: None,
                linking: Vec::new(),
                others: Vec::new(),
                copied: None,
                queued: VecDeque::new(),
                sent: None,
                edited: false,
                entity_at: None,
                list_at: None,
                types_at: None,
                types_due: true,
                edits_due: true,
                revision: 0,
                open: None,
                // std seeds its hashers' keys from the OS's randomness, like the API's token is
                // drawn.
                gestures: RandomState::new().hash_one(0),
                waiting: Vec::new(),
                changes: Vec::new(),
                reverts: Vec::new(),
                made: 0,
                shadow_done: VecDeque::new(),
                shadow_undone: VecDeque::new(),
                shadow_authoritative: false,
                prefab_baselines: HashMap::new(),
                prefab_baseline_entities: HashMap::new(),
                prefab_baseline_order: VecDeque::new(),
                undo: None,
                redo: None,
                generation: 0,
                paths: HashMap::new(),
                play: false,
            }
        }

        /// Whether the connected game supports the `children` cap parameter (protocol >= 9).
        fn protocol_children(&self) -> bool {
            self.protocol.is_some_and(|protocol| protocol >= 9)
        }

        /// Shows the game `session` names, connecting to it, or no game.
        ///
        /// What was known of the game goes. The gesture numbers go on, and the count of reaches
        /// goes up.
        fn reach(&mut self, session: Option<Session>) {
            let fresh = Self::new(&self.client);
            let (gestures, generation) = (self.gestures, self.generation);
            *self = fresh;
            self.gestures = gestures;
            self.generation = generation + 1;
            if let Some(session) = session {
                self.protocol = session.protocol;
                self.connection = Some(connect(session, self.client.clone()));
                self.state = Some("Reaching the game".to_owned());
            }
        }

        /// Takes in the game's answers since the last pass.
        ///
        /// It updates `inspector`'s pick, open rows and refusals. It picks a duplicate of
        /// several's copies once their parents are known.
        ///
        /// First it reaches the game its link has named since. It drops the picked entity's read
        /// if the pick changed in the last pass, so a stale read never shows once the pick is
        /// back. It also drops the reads of others no longer picked.
        pub(in super::super) fn update(&mut self, inspector: &mut Inspector) {
            let reach = inspector.link.borrow_mut().reach.take();
            if let Some(session) = reach {
                self.reach(session);
                if let Some(why) = inspector.link.borrow_mut().why.take() {
                    self.state = Some(why);
                }
            }
            // After a reach, so the paths are of the game reached.
            if let Some(paths) = inspector.link.borrow_mut().assets.take() {
                self.paths = paths;
            }
            let observed = inspector.link.borrow_mut().observed.take();
            if let Some((scene, guard)) = observed {
                if self.scene.is_some_and(|previous| previous != scene) {
                    self.change_scene(scene, inspector);
                }
                inspector.world = Some(scene);
                self.scene = Some(scene);
                self.status_guard = guard;
            }
            if !inspector.link.borrow().pending.is_empty() {
                self.link_guard = self.guard();
            }
            if inspector.picked != self.wanted {
                self.picked = None;
            }
            // Others still picked keep their reads.
            let ids = self.others.iter().map(|other| other.id);
            if !ids.eq(inspector.others.iter().copied()) {
                let mut kept = mem::take(&mut self.others);
                for &id in &inspector.others {
                    let at = kept.iter().position(|other| other.id == id);
                    let other = at.map(|at| kept.swap_remove(at));
                    self.others.push(other.unwrap_or(Other {
                        id,
                        read: None,
                        guard: None,
                        asked: None,
                    }));
                }
            }
            while let Some(connection) = &self.connection {
                match connection.heard.try_recv() {
                    Ok(Heard::Connected(protocol)) => {
                        self.protocol = protocol;
                        self.state = None;
                    }
                    Ok(Heard::Failed(failure)) => {
                        self.state = Some(format!("Can't reach the game: {failure}"));
                        self.connection = None;
                    }
                    Ok(Heard::Answer(answer)) => {
                        let ask = self.sent.take().expect("an answer to what was sent");
                        self.answer(ask, answer, inspector);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.state = Some(CLOSED.to_owned());
                        self.connection = None;
                    }
                }
            }
            if let Some((copied, picked)) = &self.copied {
                let all_known = copied
                    .iter()
                    .all(|id| self.tree.nodes.contains_key(id) || self.tree.dead.contains(id));
                if inspector.picked != *picked {
                    self.copied = None;
                } else if all_known {
                    let (copied, _) = self.copied.take().expect("copied");
                    let under = |id: &EntityId| {
                        (self.parent(*id)).is_some_and(|parent| copied.contains(&parent))
                    };
                    let copies: Vec<EntityId> =
                        copied.iter().copied().filter(|id| !under(id)).collect();
                    for &id in &copies {
                        self.reveal_entity(id, inspector);
                    }
                    inspector.pick_all(copies);
                }
            }
            self.wanted = inspector.picked;
            self.linking = match &inspector.link.borrow().pick {
                Some(Picking::Only(ids)) => ids.clone(),
                Some(Picking::Toggle(id)) => vec![*id],
                None => Vec::new(),
            };
        }

        /// Keep the connection but discard every answer or edit that could name an old ID.
        fn change_scene(&mut self, scene: u64, inspector: &mut Inspector) {
            let pending = !self.queued.is_empty()
                || inspector
                    .link
                    .borrow()
                    .pending
                    .iter()
                    .any(|link| !matches!(link, Linking::Seal));
            inspector.swap_to(scene);
            inspector.left = None;
            inspector.forcible = None;
            if pending {
                inspector.not_done = Some("Scene changed. Pending edits were dropped.".to_owned());
            }
            *self = Self {
                connection: self.connection.take(),
                protocol: self.protocol,
                state: self.state.take(),
                paths: mem::take(&mut self.paths),
                gestures: self.gestures,
                generation: self.generation + 1,
                sent: self.sent.take().map(|_| Ask::Discard),
                ..Self::new(&self.client)
            };
        }

        fn guard(&self) -> Option<String> {
            match &self.picked {
                Some((_, Some(entity))) => entity.guard.clone(),
                _ => self.status_guard.clone(),
            }
        }

        /// Expands any known ancestors of `id` and queues an iterative `Ask::Ancestor` walk if
        /// the chain stops at a parent whose own parent isn't cached yet.
        fn reveal_entity(&mut self, target: EntityId, inspector: &mut Inspector) {
            let mut met = HashSet::from([target]);
            let mut cur = target;
            loop {
                let Some(node) = self.tree.nodes.get(&cur) else {
                    self.reveal_queue.push_back(Reveal { cursor: cur, met });
                    return;
                };
                let Some(parent) = node.parent else {
                    return;
                };
                if !met.insert(parent) {
                    return;
                }
                inspector.expanded.insert(parent);
                cur = parent;
            }
        }

        /// Takes in `answer`, to `ask`.
        fn answer(&mut self, ask: Ask, answer: Result<String, Failure>, inspector: &mut Inspector) {
            if let Err(failure) = &answer
                && (failure.code == gg_api::codes::API_CLOSED
                    || failure.code == gg_api::codes::API_TIMEOUT)
            {
                self.state = Some(format!("{CLOSED}: {failure}"));
                self.connection = None;
                return;
            }
            if ask.edits() {
                inspector.forcible = None;
                // Reads what the edit changed at once.
                self.entity_at = None;
                self.list_at = None;
                self.edits_due = true;
                for other in &mut self.others {
                    other.asked = None;
                }
            }
            match ask {
                Ask::Discard => {}
                Ask::Types => match answer.and_then(|json| read::<gg_api::Types>(&json)) {
                    Ok(given) => match json::described(&given) {
                        Ok(described) => {
                            if given.revision != self.revision {
                                self.clear_prefab_baselines();
                            }
                            self.types = described.types;
                            self.components = described.components;
                            self.typed = true;
                            self.types_due = false;
                            self.revision = given.revision;
                            self.troubles[Of::Types as usize] = None;
                            // Reads the entity again, by these types.
                            self.entity_at = None;
                        }
                        Err(error) => {
                            let message = format!("Can't read the game's types: {error}");
                            self.trouble(Of::Types, error.code().as_str(), message);
                        }
                    },
                    Err(failure) => {
                        let message = format!("Can't read the game's types: {failure}");
                        self.trouble(Of::Types, &failure.code, message);
                    }
                },
                Ask::Probe => self.probed(answer),
                Ask::Roots { skip, .. } => self.roots_answered(skip, answer),
                Ask::Children { parent, skip, .. } => self.children_answered(parent, skip, answer),
                Ask::Filtered { with, skip, .. } => {
                    self.filtered_answered(&with, skip, answer);
                }
                Ask::Find {
                    text,
                    after,
                    bad_id_error,
                } => self.find_answered(&text, after, &bad_id_error, answer, inspector),
                Ask::FindId(id) => self.find_id_answered(id, answer, inspector),
                Ask::Ancestor(reveal) => self.ancestor_answered(reveal, answer, inspector),
                Ask::Entity(id) => {
                    let read = |picked: &Option<(EntityId, Option<Known>)>| {
                        (picked.as_ref()).is_some_and(|(of, known)| *of == id && known.is_some())
                    };
                    let first = !read(&self.picked);
                    self.entity(id, answer, inspector.picked);
                    // Opens the rows above the pick on its first read, walking remotely if needed.
                    if first && read(&self.picked) {
                        self.reveal_entity(id, inspector);
                    }
                }
                Ask::Edits => {
                    let history = answer.and_then(|json| read::<gg_api::History>(&json));
                    let authored = history.ok().and_then(|history| {
                        let mut authors = history.authors.into_iter();
                        authors.find(|authored| authored.author == self.client)
                    });
                    let first = |edits: Option<&Vec<String>>| edits?.first().cloned();
                    self.undo = authored.as_ref().and_then(|a| first(a.done.last()));
                    self.redo = authored.as_ref().and_then(|a| first(a.undone.last()));
                    // Reconcile shadow stacks only when no edits are queued or in flight.
                    let idle = !self.sent.as_ref().is_some_and(Ask::edits)
                        && !self.queued.iter().any(Ask::edits);
                    if idle {
                        let done_len = authored.as_ref().map_or(0, |a| a.done.len());
                        let undone_len = authored.as_ref().map_or(0, |a| a.undone.len());
                        if done_len == 0 {
                            self.shadow_done.clear();
                        } else {
                            while self.shadow_done.len() > done_len {
                                self.shadow_done.pop_front();
                            }
                        }
                        if undone_len == 0 {
                            self.shadow_undone.clear();
                        } else {
                            while self.shadow_undone.len() > undone_len {
                                self.shadow_undone.pop_front();
                            }
                        }
                        self.shadow_authoritative = false;
                    } else if self.shadow_authoritative {
                        self.sync_shadow_labels();
                    }
                }
                // All of the sets apply or none, like an apply.
                Ask::Set { sets, gesture, .. } => {
                    let answer = self.applied(answer, inspector);
                    for Made { number, id, edit } in sets {
                        let shown = inspector.picked == Some(id);
                        if shown {
                            inspector.refusals.retain(|refusal| {
                                refusal.component != edit.component || refusal.path != edit.path
                            });
                        }
                        match &answer {
                            Ok(_) => {
                                let set = self.waiting.iter_mut().find(|set| set.number == number);
                                if let Some(set) = set {
                                    set.applied = true;
                                }
                                self.accept_shadow_set(gesture, number);
                            }
                            Err(failure) => {
                                self.waiting.retain(|set| set.number != number);
                                self.refuse_shadow_set(gesture, number);
                                warn!(
                                    code = failure.code.as_str(),
                                    entity = %id,
                                    component = edit.component.as_str(),
                                    path = edit.path.as_str(),
                                    "{failure}"
                                );
                                if shown {
                                    let Edit {
                                        component, path, ..
                                    } = edit;
                                    let message = failure.message.clone();
                                    inspector.not_done = None;
                                    inspector.refuse(&*self, id, component, path, message);
                                }
                            }
                        }
                    }
                    if answer.is_err() {
                        self.sync_shadow_labels();
                    }
                }
                Ask::Operation {
                    command,
                    picked,
                    parent,
                    number,
                    ..
                } => match self.applied(answer, inspector) {
                    Ok(applied) => {
                        if let Command::Add(id, component, _) | Command::Remove(id, component) =
                            &command
                        {
                            inspector.forget(*id, component);
                        }
                        self.mark_applied(number);
                        let made: Vec<EntityId> = (applied.entities.iter())
                            .filter_map(|id| id.parse().ok())
                            .collect();
                        let kept = inspector.picked == picked;
                        let several = matches!(&command, Command::Duplicate(ids) if ids.len() > 1);
                        if kept && several {
                            // Copies of several, among the copies of their descendants.
                            self.copied = Some((made, picked));
                        } else if let Some(&made) = made.first().filter(|_| kept) {
                            // The entity made, picked unless the pick changed since.
                            inspector.pick(made);
                            if let Some(parent) = parent {
                                inspector.expanded.insert(parent);
                                self.reveal_entity(parent, inspector);
                            }
                        }
                    }
                    Err(failure) => {
                        self.strip_overlays(number);
                        self.refuse_shadow_operation(number);
                        // What the operation was of, logged like the local Inspector logs a
                        // refused operation.
                        let (operation, entity, component) = match &command {
                            Command::Create { .. } => ("create", None, None),
                            Command::Duplicate(ids) => ("duplicate", ids.first().copied(), None),
                            Command::Delete(ids) => ("delete", ids.first().copied(), None),
                            Command::Add(id, component, _) => ("add", Some(*id), Some(component)),
                            Command::Remove(id, component) => {
                                ("remove", Some(*id), Some(component))
                            }
                            Command::Revert(id, component, _) => {
                                ("revert", Some(*id), Some(component))
                            }
                            &Command::Unlink(id) => ("unlink", Some(id), None),
                            &Command::Reparent(id, _) => ("reparent", Some(id), None),
                            &Command::Rename(id, _) => ("rename", Some(id), None),
                            Command::Paste(ids, component, _) => {
                                ("paste", ids.first().copied(), Some(component))
                            }
                        };
                        let (entity, parent) = (entity.map(display), parent.map(display));
                        warn!(
                            code = failure.code.as_str(),
                            operation,
                            entity,
                            parent,
                            component = component.map(String::as_str),
                            "{failure}"
                        );
                        inspector.not_done = Some(failure.message);
                    }
                },
                Ask::Step {
                    step,
                    number,
                    shadow,
                } => match answer {
                    Ok(_) => {
                        // Keep speculative overlays applied until the next `Ask::Entity` refresh
                        // so there is zero flicker between the answer and the fresh read.
                        self.mark_applied(number);
                        if let Some(mut entry) = shadow {
                            entry.ops.iter_mut().for_each(ShadowOp::step);
                            self.shadow_authoritative = true;
                            match step {
                                Step::Undo | Step::ForceUndo => {
                                    push_bounded(&mut self.shadow_undone, entry);
                                }
                                Step::Redo | Step::ForceRedo => {
                                    push_bounded(&mut self.shadow_done, entry);
                                }
                            }
                        }
                        self.sync_shadow_labels();
                        inspector.forcible = None;
                        inspector.not_done = None;
                    }
                    Err(failure) => {
                        self.strip_overlays(number);
                        let code = failure.code.as_str();
                        if code == gg_world::codes::OPS_SCENE_CHANGED {
                            self.shadow_done.clear();
                            self.shadow_undone.clear();
                            self.shadow_authoritative = true;
                            self.clear_prefab_baselines();
                        } else if let Some(entry) = shadow {
                            // Preserve the shadow entry on `OPS_OVERWRITES` (for "Undo anyway" /
                            // "Redo anyway") and other refusals that did not advance the log.
                            self.shadow_authoritative = true;
                            match step {
                                Step::Undo | Step::ForceUndo => {
                                    push_bounded(&mut self.shadow_done, entry);
                                }
                                Step::Redo | Step::ForceRedo => {
                                    push_bounded(&mut self.shadow_undone, entry);
                                }
                            }
                        }
                        self.sync_shadow_labels();
                        inspector.forcible = forcing(step, code);
                        inspector.not_done = Some(failure.message);
                    }
                },
                Ask::SavePrefab(id) => {
                    match answer.and_then(|json| read::<gg_api::SavedPrefab>(&json)) {
                        Ok(saved) => {
                            self.clear_prefab_baselines();
                            inspector.not_done = None;
                            info!(entity = %id, path = saved.path, "Saved as a prefab");
                        }
                        Err(failure) => {
                            let code = failure.code.as_str();
                            warn!(code, operation = "save as a prefab", entity = %id, "{failure}");
                            inspector.not_done = Some(failure.message);
                        }
                    }
                }
            }
        }

        /// Only our own commit can advance the revision of a queued edit or an open drag.
        fn applied(
            &mut self,
            answer: Result<String, Failure>,
            inspector: &mut Inspector,
        ) -> Result<gg_api::Applied, Failure> {
            let answer = answer.and_then(|json| read::<gg_api::Applied>(&json));
            match &answer {
                Ok(applied) => {
                    inspector.not_done = applied.not_kept.as_ref().map(|why| why.message.clone());
                    if let Some(change) = &applied.change {
                        self.advance(change);
                    }
                }
                Err(failure) if failure.code == crate::codes::API_STALE_REVISION => {
                    // These edits depend on the speculative result. Drop them and read back the
                    // authoritative history before drawing any more speculative undos.
                    self.queued.clear();
                    self.waiting.clear();
                    self.changes.clear();
                    self.reverts.clear();
                    self.shadow_done.clear();
                    self.shadow_undone.clear();
                    self.shadow_authoritative = true;
                    self.sync_shadow_labels();
                    if let Some(open) = &mut self.open {
                        open.refused = true;
                    }
                    inspector.not_done = Some(failure.message.clone());
                }
                Err(_) => inspector.not_done = None,
            }
            answer
        }

        fn advance(&mut self, change: &gg_api::Change) {
            let advance = |guard: &mut Option<String>| {
                if let Some(revision) = guard
                    && *revision == change.before
                {
                    revision.clone_from(&change.revision);
                }
            };
            advance(&mut self.status_guard);
            advance(&mut self.link_guard);
            if let Some((_, Some(entity))) = &mut self.picked {
                advance(&mut entity.guard);
            }
            for other in &mut self.others {
                advance(&mut other.guard);
            }
            if let Some(open) = &mut self.open {
                advance(&mut open.guard);
            }
            for ask in &mut self.queued {
                if let Ask::Operation { guard, .. } | Ask::Set { guard, .. } = ask {
                    advance(guard);
                }
            }
        }

        fn mark_applied(&mut self, number: u64) {
            for set in &mut self.waiting {
                if set.number == number {
                    set.applied = true;
                }
            }
            for change in &mut self.changes {
                if change.number == number {
                    change.applied = true;
                }
            }
            for revert in &mut self.reverts {
                if revert.number == number {
                    revert.applied = true;
                }
            }
        }

        fn strip_overlays(&mut self, number: u64) {
            self.waiting.retain(|set| set.number != number);
            self.changes.retain(|change| change.number != number);
            self.reverts.retain(|revert| revert.number != number);
        }

        fn sync_shadow_labels(&mut self) {
            if let Some(entry) = self.shadow_done.back() {
                self.undo = Some(entry.label.clone());
            } else if self.shadow_authoritative || !self.shadow_undone.is_empty() {
                self.undo = None;
            }
            if let Some(entry) = self.shadow_undone.back() {
                self.redo = Some(entry.label.clone());
            } else if self.shadow_authoritative || !self.shadow_done.is_empty() {
                self.redo = None;
            }
        }

        /// Removes a refused non-gesture operation from the shadow stack by its unique `number`,
        /// even if later edits were pipelined after it.
        fn refuse_shadow_operation(&mut self, number: u64) {
            if let Some(at) = self
                .shadow_done
                .iter()
                .rposition(|entry| entry.number == number)
            {
                self.shadow_done.remove(at);
                self.shadow_authoritative = true;
                self.sync_shadow_labels();
                return;
            }
            for ask in &mut self.queued {
                if let Ask::Step { shadow, .. } = ask
                    && shadow.as_ref().is_some_and(|entry| entry.number == number)
                {
                    *shadow = None;
                    break;
                }
            }
        }

        /// Drops queued sets that were coalesced/replaced before transmission from `pending_sets`,
        /// and an op that no other set is of.
        fn coalesce_shadow_sets(&mut self, gesture: u64, dropped: &[Made]) {
            let Some(entry) = self
                .shadow_done
                .iter_mut()
                .rev()
                .find(|entry| entry.gesture == Some(gesture))
            else {
                return;
            };
            for made in dropped {
                entry
                    .ops
                    .retain_mut(|op| op.take_back(made.number) != Some(false));
            }
        }

        /// Marks `number` as server-accepted on its gesture's shadow entry so later refused drag
        /// updates roll back cleanly to this accepted value.
        fn accept_shadow_set(&mut self, gesture: u64, number: u64) {
            let apply = |entry: &mut ShadowEntry| {
                for op in &mut entry.ops {
                    if let ShadowOp::Set(sets) = op
                        && let Some(pos) = sets.pending_sets.iter().position(|(n, _)| *n == number)
                    {
                        let (_, change) = sets.pending_sets.remove(pos);
                        sets.accepted = Some(change);
                    }
                }
            };
            if let Some(entry) = self
                .shadow_done
                .iter_mut()
                .rev()
                .find(|entry| entry.gesture == Some(gesture))
            {
                apply(entry);
                return;
            }
            for ask in &mut self.queued {
                if let Ask::Step {
                    shadow: Some(entry),
                    ..
                } = ask
                    && entry.gesture == Some(gesture)
                {
                    apply(entry);
                    return;
                }
            }
            if let Some(entry) = self
                .shadow_undone
                .iter_mut()
                .rev()
                .find(|entry| entry.gesture == Some(gesture))
            {
                apply(entry);
            }
        }

        /// Rolls back a refused set `number` in `gesture` on the shadow stack (even when pipelined
        /// behind later edits or mid-drag after an earlier accepted update in the same gesture).
        fn refuse_shadow_set(&mut self, gesture: u64, number: u64) {
            let rollback = |entry: &mut ShadowEntry| -> bool {
                let mut touched = false;
                entry.ops.retain_mut(|op| {
                    let kept = op.take_back(number);
                    touched |= kept.is_some();
                    kept != Some(false)
                });
                touched
            };
            if let Some(at) = self
                .shadow_done
                .iter()
                .rposition(|entry| entry.gesture == Some(gesture))
            {
                if rollback(&mut self.shadow_done[at]) {
                    self.shadow_authoritative = true;
                    if self.shadow_done[at].ops.is_empty() {
                        self.shadow_done.remove(at);
                    }
                }
                return;
            }
            for ask in &mut self.queued {
                if let Ask::Step { shadow, .. } = ask
                    && shadow
                        .as_ref()
                        .is_some_and(|entry| entry.gesture == Some(gesture))
                {
                    let empty = shadow.as_mut().is_some_and(|entry| {
                        rollback(entry);
                        entry.ops.is_empty()
                    });
                    if empty {
                        *shadow = None;
                    }
                    return;
                }
            }
        }

        /// Drops unreferenced nodes from `tree.nodes` so scrolling or long sessions stay bounded.
        /// Keeps visible slices, expanded subtrees, picks, copies, and their cached ancestors so
        /// displayed rows do not flicker while refreshing.
        fn prune_tree_nodes(&mut self, keep_current_gen: bool) {
            let fetch_gen = self.tree.fetch_gen;
            let mut keep: HashSet<EntityId> = HashSet::new();
            keep.extend(self.tree.roots.ids.iter().copied());
            keep.extend(self.tree.filtered.ids.iter().copied());
            keep.extend(self.expanded.iter().copied());
            if let Some((id, _)) = self.picked {
                keep.insert(id);
            }
            if let Some(id) = self.wanted {
                keep.insert(id);
            }
            keep.extend(self.others.iter().map(|other| other.id));
            keep.extend(self.linking.iter().copied());
            if let Some((copied, picked)) = &self.copied {
                keep.extend(copied.iter().copied());
                if let Some(id) = picked {
                    keep.insert(*id);
                }
            }
            for reveal in &self.reveal_queue {
                keep.insert(reveal.cursor);
                keep.extend(reveal.met.iter().copied());
            }
            let expanded_set: HashSet<EntityId> = self.expanded.iter().copied().collect();
            let mut work: Vec<EntityId> = self.expanded.clone();
            let mut visited: HashSet<EntityId> = work.iter().copied().collect();
            while let Some(id) = work.pop() {
                if let Some(node) = self.tree.nodes.get(&id) {
                    for &child in &node.children {
                        keep.insert(child);
                        if expanded_set.contains(&child) && visited.insert(child) {
                            work.push(child);
                        }
                    }
                }
            }
            let seeds: Vec<EntityId> = keep.iter().copied().collect();
            for seed in seeds {
                let mut cur = seed;
                while let Some(parent) = self.tree.nodes.get(&cur).and_then(|node| node.parent) {
                    if !keep.insert(parent) {
                        break;
                    }
                    cur = parent;
                }
            }
            self.tree.nodes.retain(|id, node| {
                keep.contains(id) || (keep_current_gen && node.seen_gen >= fetch_gen)
            });
        }

        fn clear_prefab_baselines(&mut self) {
            self.prefab_baselines.clear();
            self.prefab_baseline_entities.clear();
            self.prefab_baseline_order.clear();
        }

        fn remove_prefab_baselines(&mut self, id: EntityId) {
            if self.prefab_baseline_entities.remove(&id).is_some() {
                self.prefab_baseline_order.retain(|&of| of != id);
                self.prefab_baselines.retain(|(of, _, _), _| *of != id);
            }
        }

        /// Handles an O(1) `Ask::Probe` answer (`skip: 0, take: 0, since`).
        fn probed(&mut self, answer: Result<String, Failure>) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) => {
                    let message = format!("Can't list the game's entities: {failure}");
                    self.trouble(Of::List, &failure.code, message);
                    return;
                }
            };
            self.types_due |= page.types != self.revision;
            self.tree.total = page.total;
            self.tree.read = true;
            self.troubles[Of::List as usize] = None;
            if page.unchanged {
                return;
            }
            self.list_revision = page.revision;
            self.tree.fetch_gen = self.tree.fetch_gen.saturating_add(1).max(1);
            self.tree.dead.clear();
            self.reading_children = None;
            self.edits_due = true;
            self.prune_tree_nodes(true);
            self.clear_prefab_baselines();
        }

        /// Handles a visible root slice (`Ask::Roots`).
        fn roots_answered(&mut self, skip: usize, answer: Result<String, Failure>) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) => {
                    let message = format!("Can't list the game's entities: {failure}");
                    self.trouble(Of::List, &failure.code, message);
                    return;
                }
            };
            self.types_due |= page.types != self.revision;
            let fetch_gen = self.tree.fetch_gen.max(1);
            self.tree.fetch_gen = fetch_gen;
            self.tree.read = true;
            let capped = self.protocol_children();
            let mut ids = Vec::with_capacity(page.entities.len());
            let mut seen = HashSet::with_capacity(page.entities.len());
            let mut missing_type = false;
            for listed in &page.entities {
                if listed
                    .components
                    .iter()
                    .any(|c| self.types.find(c).is_none())
                {
                    missing_type = true;
                }
                if let Some(id) = self.tree.upsert_listed(listed, fetch_gen, capped)
                    && seen.insert(id)
                {
                    ids.push(id);
                }
            }
            self.types_due |= missing_type;
            self.tree.root_at.clear();
            for (offset, &id) in ids.iter().enumerate() {
                self.tree.root_at.insert(id, skip + offset);
            }
            self.tree.roots = SliceCache {
                total: page.total,
                skip,
                ids,
                fetch_gen,
            };
            if self.tree.nodes.len() > MAX_CACHED_NODES {
                self.prune_tree_nodes(false);
            }
            self.troubles[Of::List as usize] = None;
        }

        /// Handles one page of an expanded parent's direct children (`Ask::Children`).
        fn children_answered(
            &mut self,
            parent: EntityId,
            skip: usize,
            answer: Result<String, Failure>,
        ) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) if failure.code == gg_world::codes::ECS_NO_ENTITY => {
                    self.reading_children = None;
                    self.tree.nodes.remove(&parent);
                    self.tree.dead.insert(parent);
                    self.troubles[Of::List as usize] = None;
                    return;
                }
                Err(failure) => {
                    self.reading_children = None;
                    let message = format!("Can't list entity {parent}'s children: {failure}");
                    self.trouble(Of::List, &failure.code, message);
                    return;
                }
            };
            self.types_due |= page.types != self.revision;
            let fetch_gen = self.tree.fetch_gen.max(1);
            self.tree.fetch_gen = fetch_gen;
            let capped = self.protocol_children();
            let reading = match self.reading_children.as_mut() {
                Some(reading) if reading.parent == parent && skip > 0 => reading,
                _ => {
                    self.reading_children = Some(ReadingChildren {
                        parent,
                        fetch_gen,
                        ids: Vec::with_capacity(page.total.min(CHILDREN_PAGE)),
                        seen: HashSet::new(),
                    });
                    self.reading_children.as_mut().expect("just set")
                }
            };
            let mut missing_type = false;
            for listed in &page.entities {
                if listed
                    .components
                    .iter()
                    .any(|c| self.types.find(c).is_none())
                {
                    missing_type = true;
                }
                if let Some(id) = self.tree.upsert_listed(listed, fetch_gen, capped)
                    && reading.seen.insert(id)
                {
                    reading.ids.push(id);
                }
            }
            self.types_due |= missing_type;
            let more = !page.entities.is_empty() && skip + page.entities.len() < page.total;
            if more {
                self.troubles[Of::List as usize] = None;
                return;
            }
            let finished = self.reading_children.take().expect("reading children");
            let has_children = !finished.ids.is_empty();
            if let Some(node) = self.tree.nodes.get_mut(&parent) {
                node.children = finished.ids;
                node.children_loaded = true;
                node.children_gen = finished.fetch_gen;
                node.seen_gen = finished.fetch_gen;
                node.has_children = has_children;
            } else {
                self.tree.nodes.insert(
                    parent,
                    CachedNode {
                        name: None,
                        parent: None,
                        children: finished.ids,
                        children_loaded: true,
                        children_gen: finished.fetch_gen,
                        seen_gen: finished.fetch_gen,
                        has_children,
                        components: Vec::new(),
                    },
                );
            }
            self.troubles[Of::List as usize] = None;
        }

        /// Handles a visible slice of component-filtered entities (`Ask::Filtered`).
        fn filtered_answered(&mut self, with: &str, skip: usize, answer: Result<String, Failure>) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) => {
                    let message = format!("Can't list the game's entities: {failure}");
                    self.trouble(Of::List, &failure.code, message);
                    return;
                }
            };
            self.types_due |= page.types != self.revision;
            let fetch_gen = self.tree.fetch_gen.max(1);
            self.tree.fetch_gen = fetch_gen;
            self.tree.read = true;
            let capped = self.protocol_children();
            let mut ids = Vec::with_capacity(page.entities.len());
            let mut seen = HashSet::with_capacity(page.entities.len());
            let mut missing_type = false;
            for listed in &page.entities {
                if listed
                    .components
                    .iter()
                    .any(|c| self.types.find(c).is_none())
                {
                    missing_type = true;
                }
                if let Some(id) = self.tree.upsert_listed(listed, fetch_gen, capped)
                    && seen.insert(id)
                {
                    ids.push(id);
                }
            }
            self.types_due |= missing_type;
            self.tree.filtered_with = Some(with.to_owned());
            self.tree.filtered = SliceCache {
                total: page.total,
                skip,
                ids,
                fetch_gen,
            };
            if self.tree.nodes.len() > MAX_CACHED_NODES {
                self.prune_tree_nodes(false);
            }
            self.troubles[Of::List as usize] = None;
        }

        /// Handles a remote Find-by-name search (`Ask::Find`).
        fn find_answered(
            &mut self,
            text: &str,
            after: Option<EntityId>,
            bad_id_error: &str,
            answer: Result<String, Failure>,
            inspector: &mut Inspector,
        ) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) => {
                    inspector.not_found = Some(failure.message);
                    return;
                }
            };
            let fetch_gen = self.tree.fetch_gen;
            let capped = self.protocol_children();
            let mut ids = Vec::with_capacity(page.entities.len());
            for listed in &page.entities {
                if let Some(id) = self.tree.upsert_listed(listed, fetch_gen, capped) {
                    ids.push(id);
                }
            }
            let start = after.and_then(|after| ids.iter().position(|&id| id == after));
            let (before, from) = ids.split_at(start.map_or(0, |at| at + 1));
            let Some(&found) = from.iter().chain(before).next() else {
                inspector.not_found =
                    Some(format!("no entity's name has `{text}`, and {bad_id_error}"));
                return;
            };
            inspector.not_found = None;
            inspector.pick(found);
            self.reveal_entity(found, inspector);
        }

        /// Handles a remote Find-by-ID lookup (`Ask::FindId`).
        fn find_id_answered(
            &mut self,
            id: EntityId,
            answer: Result<String, Failure>,
            inspector: &mut Inspector,
        ) {
            let answered = match answer.and_then(|json| read::<Answered>(&json)) {
                Ok(answered) => answered,
                Err(failure) if failure.code == gg_world::codes::ECS_NO_ENTITY => {
                    self.tree.nodes.remove(&id);
                    self.tree.dead.insert(id);
                    inspector.not_found = Some(format!("no entity has ID {id}"));
                    return;
                }
                Err(failure) => {
                    inspector.not_found = Some(failure.message);
                    return;
                }
            };
            let entity = self.parse_answered(id, answered);
            self.tree
                .upsert_entity(&entity, self.tree.fetch_gen, self.protocol_children());
            inspector.not_found = None;
            inspector.pick(id);
            self.reveal_entity(id, inspector);
        }

        /// Handles one step of an iterative ancestor reveal (`Ask::Ancestor`).
        fn ancestor_answered(
            &mut self,
            mut reveal: Reveal,
            answer: Result<String, Failure>,
            inspector: &mut Inspector,
        ) {
            let Ok(answered) = answer.and_then(|json| read::<Answered>(&json)) else {
                return;
            };
            let entity = self.parse_answered(reveal.cursor, answered);
            let parent = entity.parent;
            self.tree
                .upsert_entity(&entity, self.tree.fetch_gen, self.protocol_children());
            let mut next = parent;
            while let Some(up) = next {
                if !reveal.met.insert(up) {
                    return;
                }
                inspector.expanded.insert(up);
                if let Some(node) = self.tree.nodes.get(&up) {
                    next = node.parent;
                } else {
                    reveal.cursor = up;
                    self.reveal_queue.push_front(reveal);
                    return;
                }
            }
        }

        fn parse_answered(&self, id: EntityId, answered: Answered) -> Known {
            let order = |name: &String| self.components.iter().position(|(n, _)| n == name);
            let mut components: Vec<(String, JsonValue)> =
                answered.components.into_iter().collect();
            components.sort_by_key(|(name, _)| order(name).unwrap_or(usize::MAX));
            let names = Names(&self.types);
            let values = components
                .iter()
                .map(|(name, value)| {
                    let index = self
                        .types
                        .find(name)
                        .ok_or_else(|| format!("`{name}` is a type the game hasn't described"))?;
                    json::read(value, &Type::Named(index), &names)
                        .map_err(|error| error.to_string())
                })
                .collect();
            let children: Vec<EntityId> = answered
                .children
                .iter()
                .filter_map(|child| child.parse().ok())
                .collect();
            let has_children = !children.is_empty() || answered.children_more > 0;
            Known {
                id,
                guard: answered
                    .observation
                    .filter(|seen| seen.guarded)
                    .map(|seen| seen.revision),
                name: answered.name,
                parent: answered.parent.and_then(|parent| parent.parse().ok()),
                children,
                children_more: answered.children_more,
                has_children,
                components: components.into_iter().map(|(name, _)| name).collect(),
                values,
                space: answered
                    .space
                    .as_ref()
                    .and_then(|space| space_of(space, &names)),
                bounds: answered.bounds,
                instance: answered.instance,
            }
        }

        /// Caches un-overridden component and field values from a prefab instance entity so
        /// subsequent `Command::Revert` can snap values back immediately.
        fn record_prefab_baselines(&mut self, entity: &Known) {
            let Some(instance) = &entity.instance else {
                self.remove_prefab_baselines(entity.id);
                return;
            };
            let key = (
                instance.root.clone(),
                instance.prefab.clone(),
                instance.link.clone(),
            );
            if self.prefab_baseline_entities.get(&entity.id) != Some(&key) {
                self.remove_prefab_baselines(entity.id);
                self.prefab_baseline_entities.insert(entity.id, key);
            }
            self.prefab_baseline_order.retain(|&of| of != entity.id);
            self.prefab_baseline_order.push_back(entity.id);

            let insert_baseline =
                |baselines: &mut HashMap<(EntityId, String, String), Value>,
                 order: &mut VecDeque<EntityId>,
                 entities: &mut HashMap<EntityId, (String, String, Option<String>)>,
                 key: (EntityId, String, String),
                 val: Value| {
                    while !baselines.contains_key(&key)
                        && baselines.len() >= PREFAB_BASELINES_CAP
                        && order.len() > 1
                    {
                        if let Some(evict) = order.pop_front() {
                            entities.remove(&evict);
                            baselines.retain(|(of, _, _), _| *of != evict);
                        }
                    }
                    if baselines.contains_key(&key) || baselines.len() < PREFAB_BASELINES_CAP {
                        baselines.insert(key, val);
                    }
                };

            for (comp, val) in entity.components.iter().zip(&entity.values) {
                let Ok(value) = val else {
                    continue;
                };
                if instance.added.iter().any(|added| added == comp) {
                    self.prefab_baselines
                        .retain(|(of, c, _), _| *of != entity.id || c != comp);
                    continue;
                }
                match instance.overrides.get(comp) {
                    None => {
                        insert_baseline(
                            &mut self.prefab_baselines,
                            &mut self.prefab_baseline_order,
                            &mut self.prefab_baseline_entities,
                            (entity.id, comp.clone(), String::new()),
                            value.clone(),
                        );
                        if let Value::Struct(fields) = value {
                            for (field_name, field_val) in fields {
                                insert_baseline(
                                    &mut self.prefab_baselines,
                                    &mut self.prefab_baseline_order,
                                    &mut self.prefab_baseline_entities,
                                    (entity.id, comp.clone(), field_name.to_string()),
                                    field_val.clone(),
                                );
                            }
                        }
                    }
                    Some(overridden) => {
                        if let Value::Struct(fields) = value {
                            for (field_name, field_val) in fields {
                                if !overridden.iter().any(|f| f == field_name.as_ref()) {
                                    insert_baseline(
                                        &mut self.prefab_baselines,
                                        &mut self.prefab_baseline_order,
                                        &mut self.prefab_baseline_entities,
                                        (entity.id, comp.clone(), field_name.to_string()),
                                        field_val.clone(),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            while self.prefab_baseline_order.len() > PREFAB_BASELINE_ENTITIES_CAP {
                if let Some(evict) = self.prefab_baseline_order.pop_front() {
                    self.prefab_baseline_entities.remove(&evict);
                    self.prefab_baselines.retain(|(of, _, _), _| *of != evict);
                }
            }
        }

        /// Takes in entity `id`.
        ///
        /// If `id` is still `picked`, it takes its values, read by the game's types. If `id` is
        /// another still picked, it takes its place. It drops the applied sets, changes, and
        /// reverts of `id` and of any unpicked entity, because they now show. Another picked
        /// entity's applied overlays wait for its own read.
        fn entity(
            &mut self,
            id: EntityId,
            answer: Result<String, Failure>,
            picked: Option<EntityId>,
        ) {
            let other = self.others.iter().position(|other| other.id == id);
            let picks = |of: EntityId| Some(of) == picked || self.others.iter().any(|o| o.id == of);
            let applied = |of: EntityId, applied: bool| !applied || (of != id && picks(of));
            self.waiting.retain(|set| applied(set.id, set.applied));
            self.changes
                .retain(|change| applied(change.id, change.applied));
            self.reverts
                .retain(|revert| applied(revert.id, revert.applied));
            let other = other.filter(|_| picked != Some(id));
            let answered = match answer.and_then(|json| read::<Answered>(&json)) {
                Ok(answered) => answered,
                // Despawned.
                Err(failure) if failure.code == gg_world::codes::ECS_NO_ENTITY => {
                    self.tree.nodes.remove(&id);
                    self.tree.dead.insert(id);
                    self.remove_prefab_baselines(id);
                    self.troubles[Of::Entity as usize] = None;
                    if picked == Some(id) {
                        self.picked = Some((id, None));
                    } else if let Some(at) = other {
                        self.others[at].read = Some(None);
                    }
                    return;
                }
                Err(failure) => {
                    if picked == Some(id) || other.is_some() {
                        let message = format!("Can't read entity {id}: {failure}");
                        self.trouble(Of::Entity, &failure.code, message);
                    }
                    return;
                }
            };
            self.troubles[Of::Entity as usize] = None;
            // The editor's status is on another connection. Keep the guard on the old pick
            // until status catches up and drops that pick.
            if let Some(seen) = &answered.observation
                && self
                    .scene
                    .is_some_and(|scene| seen.scene_generation != scene)
            {
                return;
            }
            let entity = self.parse_answered(id, answered);
            self.types_due |= entity
                .components
                .iter()
                .any(|name| self.types.find(name).is_none());
            self.tree
                .upsert_entity(&entity, self.tree.fetch_gen, self.protocol_children());
            self.record_prefab_baselines(&entity);
            if picked == Some(id) {
                self.picked = Some((id, Some(entity)));
            } else if let Some(at) = other {
                self.others[at].read = Some(self.place(&entity));
                self.others[at].guard = entity.guard;
            }
        }

        /// Where `picked` is, by the last read of it, if that gave its transform and space.
        pub(in super::super) fn placed(&self, picked: Option<EntityId>) -> Option<Placement> {
            let (id, Some(entity)) = self.picked.as_ref()? else {
                return None;
            };
            if picked != Some(*id) {
                return None;
            }
            self.place(entity)
        }

        /// `picked`'s component `name`, by the last read of it, with its waiting sets applied in
        /// order ([`InspectorLink::component`]).
        ///
        /// [`InspectorLink::component`]: crate::inspector::InspectorLink::component
        pub(in super::super) fn component(
            &self,
            picked: Option<EntityId>,
            name: &str,
        ) -> Option<(EntityId, Value)> {
            let (id, Some(entity)) = self.picked.as_ref()? else {
                return None;
            };
            if picked != Some(*id) {
                return None;
            }
            let at = entity.components.iter().position(|named| named == name)?;
            let mut value = entity.values.get(at)?.as_ref().ok()?.clone();
            for set in self
                .waiting
                .iter()
                .filter(|set| set.id == *id && set.edit.component == name)
            {
                apply_edit_to_value(&mut value, &set.edit.path, &set.edit.value);
            }
            Some((*id, value))
        }

        /// Reads the currently drawn value of `(id, component, path)` (including any `waiting`
        /// sets) so shadow undo/redo records the exact pre-edit value.
        fn current_value(&self, id: EntityId, component: &str, path: &str) -> Option<Value> {
            let (of, Some(entity)) = self.picked.as_ref()? else {
                return None;
            };
            if *of != id {
                return None;
            }
            let at = entity
                .components
                .iter()
                .position(|named| named == component)?;
            let mut comp_val = entity.values.get(at)?.as_ref().ok()?.clone();
            for set in self
                .waiting
                .iter()
                .filter(|set| set.id == id && set.edit.component == component)
            {
                apply_edit_to_value(&mut comp_val, &set.edit.path, &set.edit.value);
            }
            read_path_value(&comp_val, path)
        }

        /// Where `entity` is, by a read of it, if that gave its transform and space.
        fn place(&self, entity: &Known) -> Option<Placement> {
            let at = entity
                .components
                .iter()
                .position(|name| name == "Transform")?;
            let local = entity.values.get(at)?.as_ref().ok()?;
            Some(Placement {
                id: entity.id,
                local: Transform::from_value(local).ok()?,
                space: entity.space?,
                bounds: (entity.bounds)
                    .map(|sphere| (DVec3::from_array(sphere.center), sphere.radius)),
                node: entity.components.iter().any(|name| name == "ModelNode"),
                generation: self.generation,
            })
        }

        /// [`InspectorLink::along`] for `picks` (the active one last).
        ///
        /// Gives the picks with a place, by their last reads and the sets waiting for the game,
        /// except those under another pick. `None` until a read of each pick, the active one too,
        /// has come since it was picked.
        ///
        /// [`InspectorLink::along`]: crate::inspector::InspectorLink::along
        pub(in super::super) fn along(&self, picks: &[EntityId]) -> Option<Vec<Placement>> {
            let &active = picks.last()?;
            let (_, Some(entity)) = self.picked.as_ref()? else {
                return None;
            };
            let mut along = Vec::new();
            for &id in picks {
                let placed = match self.others.iter().find(|other| other.id == id) {
                    Some(other) => {
                        let read = other.read?;
                        if read.is_some() && other.guard != entity.guard {
                            return None;
                        }
                        read
                    }
                    None if id == active => Some(self.placed(Some(id))?),
                    // Picked since the last update, so no read of it has come.
                    None => return None,
                };
                if self.under_one_of(id, picks) {
                    continue;
                }
                along.extend(placed.map(|placed| self.waited(placed)));
            }
            Some(along)
        }

        /// Whether an ancestor of `id` is in `picks`.
        ///
        /// The walk stops at an ancestor met again. A hierarchy built from reads at two moments
        /// may hold one.
        fn under_one_of(&self, id: EntityId, picks: &[EntityId]) -> bool {
            let mut met = HashSet::from([id]);
            let mut up = self.parent(id);
            while let Some(parent) = up.filter(|&parent| met.insert(parent)) {
                if picks.contains(&parent) {
                    return true;
                }
                up = self.parent(parent);
            }
            false
        }

        /// `placed`, with the waiting sets of its transform's fields applied in order.
        ///
        /// Each applies whole, by vector component, or by Euler rotation axis in radians.
        fn waited(&self, mut placed: Placement) -> Placement {
            /// A transform's vector a set reaches: its translation, of `f64`s, or its scale.
            enum Axes<'a> {
                Wide(&'a mut DVec3),
                Narrow(&'a mut Vec3),
            }
            let sets = self.waiting.iter().filter(|set| set.id == placed.id);
            let local = &mut placed.local;
            for Edit {
                component,
                path,
                value,
            } in sets.map(|set| &set.edit)
            {
                if component != "Transform" {
                    continue;
                }
                let (field, axis) = match path.split_once('.') {
                    Some((field, axis)) => (field, Some(axis)),
                    None => (path.as_str(), None),
                };
                let vector = match field {
                    "translation" => Axes::Wide(&mut local.translation),
                    "scale" => Axes::Narrow(&mut local.scale),
                    "rotation" => {
                        match (axis, value) {
                            (None, &Value::Quat(rotation)) => local.rotation = rotation,
                            (Some(axis), &Value::F32(angle))
                                if angle.is_finite()
                                    && local.rotation.is_finite()
                                    && local.rotation.is_normalized() =>
                            {
                                if let Some(i) =
                                    ["x", "y", "z"].iter().position(|&name| name == axis)
                                {
                                    local.rotation = math::with_angle(local.rotation, i, angle);
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    _ => continue,
                };
                let i = axis.and_then(|axis| ["x", "y", "z"].iter().position(|&name| name == axis));
                match (vector, axis, i, value) {
                    (Axes::Wide(vector), None, _, &Value::DVec3(whole)) => *vector = whole,
                    (Axes::Wide(vector), Some(_), Some(i), &Value::F64(x)) => vector[i] = x,
                    (Axes::Narrow(vector), None, _, &Value::Vec3(whole)) => *vector = whole,
                    (Axes::Narrow(vector), Some(_), Some(i), &Value::F32(x)) => vector[i] = x,
                    _ => {}
                }
            }
            placed
        }

        /// What waits for the game.
        ///
        /// That is the sets of `picked`'s fields, the adds and removes, the pending prefab
        /// reverts, and the client's edits Undo and Redo would step through.
        pub(in super::super) fn pending(&self, picked: Option<EntityId>) -> Pending {
            let waiting = self.waiting.iter().filter(|set| Some(set.id) == picked);
            let changes = self.changes.iter();
            let reverts = self
                .reverts
                .iter()
                .filter(|revert| Some(revert.id) == picked);
            Pending {
                waiting: waiting.map(|set| set.edit.clone()).collect(),
                changes: changes
                    .map(|change| (change.id, change.component.clone(), change.adds))
                    .collect(),
                reverts: reverts
                    .map(|r| Reverting {
                        id: r.id,
                        component: r.component.clone(),
                        path: r.path.clone(),
                    })
                    .collect(),
                undo: self.undo.clone(),
                redo: self.redo.clone(),
            }
        }

        /// Sends the game what a pass did, queued like [`Inspector::queue`].
        ///
        /// It queues, in order:
        ///
        /// 1. the link's sets, creates and seals;
        /// 2. the pass's sets of the picked entity's fields (a gesture's sets of one field are one
        ///    edit);
        /// 3. its operations, each ending the gesture going on, like the link's creates;
        /// 4. the step the Edit menu or keys chose.
        ///
        /// Then it asks for what's next.
        pub(in super::super) fn send(&mut self, pass: Pass, inspector: &mut Inspector) {
            let Pass {
                sets,
                angle,
                operations,
                saves,
                cues,
                chosen,
                copied,
                view,
                find,
                reveal,
            } = pass;
            if copied.is_some() {
                inspector.copied = copied;
            }
            if let Some(view) = view {
                self.view = view;
            } else {
                self.view.with = inspector.with.clone();
            }
            if let Some(find) = find {
                self.pending_find = Some(find);
            }
            for id in reveal {
                self.reveal_entity(id, inspector);
            }
            // Keep a sorted snapshot of expanded IDs for deterministic child fetching.
            self.expanded.clear();
            self.expanded.extend(inspector.expanded.iter().copied());
            self.expanded.sort_unstable();

            // A change of how edits go ends the edit going on, so no apply mixes the two.
            let play = inspector.link.borrow().play == Play::CopyOnly;
            if play != mem::replace(&mut self.play, play) {
                self.open = None;
            }
            let mut linked = mem::take(&mut inspector.link.borrow_mut().pending);
            for linking in linked.drain(..) {
                match linking {
                    Linking::Set(id, edit) => self.set(id, edit, Gesture::Link),
                    Linking::Create(components) => {
                        let parent = None;
                        let create = Command::Create { parent, components };
                        self.operation(create, inspector.picked);
                    }
                    Linking::Delete => {
                        let uppermost = inspector.uppermost(self);
                        if !uppermost.is_empty() {
                            self.operation(Command::Delete(uppermost), inspector.picked);
                        }
                    }
                    Linking::Seal => self.end(Gesture::Link),
                }
            }
            // The emptied list is kept for its memory.
            inspector.link.borrow_mut().pending = linked;
            if cues.pressed {
                self.end(Gesture::Panels);
            }
            if let Some(id) = inspector.picked {
                for edit in sets {
                    let field = Some(field_set(id, &edit, angle.as_deref()));
                    self.set_field(id, edit, Gesture::Panels, field);
                }
            }
            for command in operations {
                self.operation(command, inspector.picked);
            }
            for id in saves {
                self.open = None;
                self.queued.push_back(Ask::SavePrefab(id));
            }
            if cues.released || !cues.held {
                self.end(Gesture::Panels);
            }
            if let Some(step) = chosen.or(cues.step) {
                self.step(step);
                inspector.link.borrow_mut().stepped += 1;
            }
            // The link counts as queued until a read shows each set. So a tool drawing a field as
            // it set it doesn't revert to the earlier read's value.
            let link = &mut *inspector.link.borrow_mut();
            link.queued = !self.waiting.is_empty();
            self.ask_next(inspector.picked);
            // With no connection, edits can't be sent and never reach the game.
            let sent = self.sent.as_ref().is_some_and(Ask::edits);
            link.unanswered = self.connection.is_some() && (sent || !self.queued.is_empty());
        }

        /// Queues a remote undo or redo and emits speculative overlays from the shadow stack so
        /// the panel draws the reverted/redone state immediately without waiting for a round trip.
        fn step(&mut self, step: Step) {
            self.open = None;
            self.made += 1;
            let number = self.made;
            let is_undo = matches!(step, Step::Undo | Step::ForceUndo);
            let mut shadow = if is_undo {
                self.shadow_done.pop_back()
            } else {
                self.shadow_undone.pop_back()
            };
            if let Some(entry) = &mut shadow {
                self.shadow_authoritative = true;
                if is_undo {
                    // Undo reverses ops in reverse order.
                    for op in entry.ops.iter_mut().rev() {
                        match op {
                            ShadowOp::Set(sets) => {
                                let change = &sets.change;
                                let Some(before) = &change.before else {
                                    continue;
                                };
                                let now = self.current_value(sets.id, &sets.component, &sets.path);
                                let value = set_back(change.angle, now.as_ref(), before);
                                sets.stepped = now.map(|now| change.stepped(value.clone(), now));
                                self.waiting.push(Waiting {
                                    number,
                                    id: sets.id,
                                    edit: Edit {
                                        component: sets.component.clone(),
                                        path: sets.path.clone(),
                                        value,
                                    },
                                    applied: false,
                                });
                            }
                            ShadowOp::Revert {
                                id,
                                component,
                                path,
                                before: Some(value),
                                ..
                            } => {
                                self.waiting.push(Waiting {
                                    number,
                                    id: *id,
                                    edit: Edit {
                                        component: component.clone(),
                                        path: path.clone(),
                                        value: value.clone(),
                                    },
                                    applied: false,
                                });
                            }
                            ShadowOp::Add { id, component } => {
                                self.changes.push(Changing {
                                    number,
                                    id: *id,
                                    component: component.clone(),
                                    adds: false,
                                    applied: false,
                                });
                            }
                            ShadowOp::Remove { id, component } => {
                                self.changes.push(Changing {
                                    number,
                                    id: *id,
                                    component: component.clone(),
                                    adds: true,
                                    applied: false,
                                });
                            }
                            ShadowOp::Revert { before: None, .. } | ShadowOp::Other => {}
                        }
                    }
                } else {
                    // Redo re-applies ops in forward order.
                    for op in &mut entry.ops {
                        match op {
                            ShadowOp::Set(sets) => {
                                let change = &sets.change;
                                let angle = match (change.angle, &change.before) {
                                    (Some(angle), &Some(Value::Quat(before))) => {
                                        Some(angle.reversed(before))
                                    }
                                    _ => None,
                                };
                                let now = self.current_value(sets.id, &sets.component, &sets.path);
                                let value = set_back(angle, now.as_ref(), &change.after);
                                sets.stepped = now.map(|now| change.stepped(now, value.clone()));
                                self.waiting.push(Waiting {
                                    number,
                                    id: sets.id,
                                    edit: Edit {
                                        component: sets.component.clone(),
                                        path: sets.path.clone(),
                                        value,
                                    },
                                    applied: false,
                                });
                            }
                            ShadowOp::Add { id, component } => {
                                self.changes.push(Changing {
                                    number,
                                    id: *id,
                                    component: component.clone(),
                                    adds: true,
                                    applied: false,
                                });
                            }
                            ShadowOp::Remove { id, component } => {
                                self.changes.push(Changing {
                                    number,
                                    id: *id,
                                    component: component.clone(),
                                    adds: false,
                                    applied: false,
                                });
                            }
                            ShadowOp::Revert {
                                id,
                                component,
                                path,
                                baseline,
                                ..
                            } => {
                                self.reverts.push(RevertingItem {
                                    number,
                                    id: *id,
                                    component: component.clone(),
                                    path: path.clone(),
                                    applied: false,
                                });
                                if let Some(value) = baseline {
                                    self.waiting.push(Waiting {
                                        number,
                                        id: *id,
                                        edit: Edit {
                                            component: component.clone(),
                                            path: path.clone(),
                                            value: value.clone(),
                                        },
                                        applied: false,
                                    });
                                }
                            }
                            ShadowOp::Other => {}
                        }
                    }
                }
            }
            self.sync_shadow_labels();
            self.queued.push_back(Ask::Step {
                step,
                number,
                shadow,
            });
        }

        /// Sets the field `edit` changes of `id`, in `gesture`'s edit.
        ///
        /// It begins that edit if another edit or none goes on, or the panels' of another field.
        /// Only the latest set of a field in the gesture waits to be sent, after those made since
        /// its last.
        fn set(&mut self, id: EntityId, edit: Edit, gesture: Gesture) {
            let field = (gesture == Gesture::Panels).then(|| field_set(id, &edit, None));
            self.set_field(id, edit, gesture, field);
        }

        /// [`set`](Self::set), of the panels' `field` ([`Open::field`]).
        fn set_field(
            &mut self,
            id: EntityId,
            edit: Edit,
            gesture: Gesture,
            field: Option<(EntityId, String, String)>,
        ) {
            if self
                .open
                .as_ref()
                .is_none_or(|open| open.gesture != gesture || open.field != field)
            {
                self.gestures = self.gestures.wrapping_add(1);
                let guard = match gesture {
                    Gesture::Link => self.link_guard.clone().or_else(|| self.guard()),
                    Gesture::Panels => self.guard(),
                };
                self.open = Some(Open {
                    gesture,
                    field,
                    number: self.gestures,
                    guard,
                    refused: false,
                });
            }
            let open = self.open.as_ref().expect("a gesture");
            if open.refused {
                return;
            }
            let number = open.number;
            let guard = open.guard.clone();
            // Sets are queued one at a time, like `ask_next` sends them.
            let same = self.queued.iter().position(|ask| {
                matches!(ask, Ask::Set { sets, gesture, .. }
                    if *gesture == number && sets.iter().any(|set| set.id == id
                        && set.edit.component == edit.component && set.edit.path == edit.path))
            });
            if let Some(Ask::Set { sets, .. }) = same.and_then(|at| self.queued.remove(at)) {
                self.waiting
                    .retain(|set| sets.iter().all(|made| made.number != set.number));
                self.coalesce_shadow_sets(number, &sets);
            }
            self.made += 1;
            let op_number = self.made;
            if !self.play {
                self.record_shadow_set(number, op_number, id, &edit);
            }
            self.waiting.push(Waiting {
                number: op_number,
                id,
                edit: edit.clone(),
                applied: false,
            });
            let made = Made {
                number: op_number,
                id,
                edit,
            };
            self.queued.push_back(Ask::Set {
                sets: vec![made],
                gesture: number,
                play: self.play,
                guard,
            });
        }

        /// The field that the set `edit` of `id` sets, and what the set does to it.
        fn change(&self, id: EntityId, edit: &Edit) -> (String, Change) {
            if let Value::F32(to) = edit.value
                && let Some((rotation, axis)) = edit.path.rsplit_once('.')
                && let Some((axis, _)) = (0..).zip(["x", "y", "z"]).find(|(_, name)| *name == axis)
                && let Some(Value::Quat(now)) = self.current_value(id, &edit.component, rotation)
            {
                let angle = Angle::set(now, axis, to);
                let change = Change {
                    before: Some(Value::Quat(now)),
                    after: Value::Quat(angle.left),
                    angle: Some(angle),
                };
                return (rotation.to_owned(), change);
            }
            let change = Change {
                before: self.current_value(id, &edit.component, &edit.path),
                after: edit.value.clone(),
                angle: None,
            };
            (edit.path.clone(), change)
        }

        fn record_shadow_set(&mut self, gesture: u64, number: u64, id: EntityId, edit: &Edit) {
            let (field, later) = self.change(id, edit);
            if let Some(entry) = self
                .shadow_done
                .back_mut()
                .filter(|entry| entry.gesture == Some(gesture))
            {
                for op in &mut entry.ops {
                    if let ShadowOp::Set(sets) = op
                        && sets.id == id
                        && sets.component == edit.component
                        && sets.path == field
                    {
                        sets.change = sets.change.joined(later);
                        sets.pending_sets.push((number, sets.change.clone()));
                        return;
                    }
                }
                let set = ShadowOp::set(id, &edit.component, field, later, Some(number));
                entry.ops.push(set);
                return;
            }
            self.shadow_undone.clear();
            self.shadow_authoritative = true;
            let at = crate::reflect::join(&edit.component, &edit.path);
            push_bounded(
                &mut self.shadow_done,
                ShadowEntry {
                    gesture: Some(gesture),
                    number,
                    label: format!("set `{at}` of {id}"),
                    ops: vec![ShadowOp::set(
                        id,
                        &edit.component,
                        field,
                        later,
                        Some(number),
                    )],
                },
            );
            self.sync_shadow_labels();
        }

        /// The next queued request `ask`.
        ///
        /// A set takes with it, in one apply, the sets queued just after it of the same field of
        /// other entities in the same gesture.
        fn with_its_gesture(&mut self, mut ask: Ask) -> Ask {
            let Ask::Set { sets, gesture, .. } = &mut ask else {
                return ask;
            };
            while let Some(Ask::Set {
                sets: next,
                gesture: of,
                ..
            }) = self.queued.front()
            {
                let first = &sets[0].edit;
                let joins = |made: &Made| {
                    made.edit.component == first.component
                        && made.edit.path == first.path
                        && sets.iter().all(|set| set.id != made.id)
                };
                if *of != *gesture || !next.iter().all(joins) {
                    break;
                }
                let Some(Ask::Set { sets: next, .. }) = self.queued.pop_front() else {
                    unreachable!("a set at the front");
                };
                sets.extend(next);
            }
            ask
        }

        /// Ends `gesture`'s edit, if it goes on.
        fn end(&mut self, gesture: Gesture) {
            if self
                .open
                .as_ref()
                .is_some_and(|open| open.gesture == gesture)
            {
                self.open = None;
            }
        }

        /// Sends `command`, an operation the menus chose while `picked` was picked. It ends the
        /// gesture going on.
        fn operation(&mut self, command: Command, picked: Option<EntityId>) {
            self.open = None;
            self.made += 1;
            let number = self.made;
            let parent = match &command {
                Command::Create { parent, .. } => *parent,
                Command::Duplicate(ids) => ids.first().and_then(|&id| self.parent(id)),
                _ => None,
            };
            let shadow_entry = match &command {
                Command::Add(id, component, _) => {
                    self.changes.push(Changing {
                        number,
                        id: *id,
                        component: component.clone(),
                        adds: true,
                        applied: false,
                    });
                    Some(ShadowEntry {
                        gesture: None,
                        number,
                        label: format!("add `{component}` to {id}"),
                        ops: vec![ShadowOp::Add {
                            id: *id,
                            component: component.clone(),
                        }],
                    })
                }
                Command::Remove(id, component) => {
                    self.changes.push(Changing {
                        number,
                        id: *id,
                        component: component.clone(),
                        adds: false,
                        applied: false,
                    });
                    Some(ShadowEntry {
                        gesture: None,
                        number,
                        label: format!("remove `{component}` of {id}"),
                        ops: vec![ShadowOp::Remove {
                            id: *id,
                            component: component.clone(),
                        }],
                    })
                }
                Command::Revert(id, component, path) => {
                    let before = self.current_value(*id, component, path);
                    let baseline = self
                        .prefab_baselines
                        .get(&(*id, component.clone(), path.clone()))
                        .cloned();
                    self.reverts.push(RevertingItem {
                        number,
                        id: *id,
                        component: component.clone(),
                        path: path.clone(),
                        applied: false,
                    });
                    if let Some(value) = &baseline {
                        self.waiting.push(Waiting {
                            number,
                            id: *id,
                            edit: Edit {
                                component: component.clone(),
                                path: path.clone(),
                                value: value.clone(),
                            },
                            applied: false,
                        });
                    }
                    let at = crate::reflect::join(component, path);
                    Some(ShadowEntry {
                        gesture: None,
                        number,
                        label: format!("revert `{at}` of {id}"),
                        ops: vec![ShadowOp::Revert {
                            id: *id,
                            component: component.clone(),
                            path: path.clone(),
                            before,
                            baseline,
                        }],
                    })
                }
                Command::Paste(ids, component, value) => {
                    let mut ops = Vec::with_capacity(ids.len());
                    for &id in ids {
                        let before = self.current_value(id, component, "");
                        self.waiting.push(Waiting {
                            number,
                            id,
                            edit: Edit {
                                component: component.clone(),
                                path: String::new(),
                                value: value.clone(),
                            },
                            applied: false,
                        });
                        let change = Change {
                            before,
                            after: value.clone(),
                            angle: None,
                        };
                        ops.push(ShadowOp::set(id, component, String::new(), change, None));
                    }
                    let first = ids.first().copied();
                    Some(ShadowEntry {
                        gesture: None,
                        number,
                        label: first.map_or_else(
                            || format!("set `{component}`"),
                            |id| format!("set `{component}` of {id}"),
                        ),
                        ops,
                    })
                }
                Command::Rename(id, name) => {
                    let has_name = self.name(*id).is_some();
                    let op = if has_name {
                        let change = Change {
                            before: self.current_value(*id, "Name", "0"),
                            after: Value::String(name.clone()),
                            angle: None,
                        };
                        ShadowOp::set(*id, "Name", "0".to_owned(), change, None)
                    } else {
                        ShadowOp::Add {
                            id: *id,
                            component: "Name".to_owned(),
                        }
                    };
                    Some(ShadowEntry {
                        gesture: None,
                        number,
                        label: format!("rename {id}"),
                        ops: vec![op],
                    })
                }
                Command::Create { .. }
                | Command::Delete(_)
                | Command::Duplicate(_)
                | Command::Unlink(_)
                | Command::Reparent(..) => Some(ShadowEntry {
                    gesture: None,
                    number,
                    label: "edit".to_owned(),
                    ops: vec![ShadowOp::Other],
                }),
            };
            if !self.play
                && let Some(entry) = shadow_entry
            {
                self.shadow_undone.clear();
                self.shadow_authoritative = true;
                push_bounded(&mut self.shadow_done, entry);
                self.sync_shadow_labels();
            }
            self.queued.push_back(Ask::Operation {
                command,
                picked,
                parent,
                number,
                play: self.play,
                guard: self.guard(),
            });
        }

        /// Next lazy tree slice or expanded-parent fetch needed for the current viewport, if any.
        fn next_tree_ask(&self) -> Option<Ask> {
            let fetch_gen = self.tree.fetch_gen;
            if fetch_gen == 0 {
                return None;
            }
            // Continue an in-progress child pagination first.
            if let Some(reading) = &self.reading_children {
                return Some(Ask::Children {
                    parent: reading.parent,
                    skip: reading.ids.len(),
                    take: CHILDREN_PAGE,
                });
            }
            if let Some(with) = &self.view.with {
                let same_filter = self.tree.filtered_with.as_deref() == Some(with.as_str());
                if !same_filter || !self.tree.filtered.covers(fetch_gen, &self.view.window) {
                    let skip = self.view.window.start;
                    let take = self.view.window.len().clamp(1, PAGE);
                    return Some(Ask::Filtered {
                        with: with.clone(),
                        skip,
                        take,
                    });
                }
                return None;
            }
            // Hierarchy tree mode: ensure visible roots window is fresh first.
            if !self.tree.roots.covers(fetch_gen, &self.view.window) {
                let skip = self.view.window.start;
                let take = self.view.window.len().clamp(1, PAGE);
                return Some(Ask::Roots { skip, take });
            }
            // Then refresh children of any expanded parent that is stale for `fetch_gen`.
            for &id in &self.expanded {
                let Some(node) = self.tree.nodes.get(&id) else {
                    continue;
                };
                if (node.has_children || !node.children_loaded) && node.children_gen != fetch_gen {
                    return Some(Ask::Children {
                        parent: id,
                        skip: 0,
                        take: CHILDREN_PAGE,
                    });
                }
            }
            None
        }

        /// Sends the next request, if none waits for its answer, in the module's order.
        fn ask_next(&mut self, picked: Option<EntityId>) {
            if self.connection.is_none() || self.sent.is_some() {
                return;
            }
            let due = |at: Option<Instant>, every| at.is_none_or(|at| at.elapsed() >= every);
            let entity_due = picked.is_some_and(|id| {
                let stale = self.picked.as_ref().is_none_or(|(of, _)| *of != id);
                stale || due(self.entity_at, ENTITY_EVERY)
            });
            let types = (!self.typed || self.types_due) && due(self.types_at, LIST_EVERY);
            let next_copy = self.copied.as_ref().and_then(|(copied, _)| {
                copied
                    .iter()
                    .copied()
                    .find(|id| !self.tree.nodes.contains_key(id) && !self.tree.dead.contains(id))
            });
            let ask = if types {
                self.types_at = Some(Instant::now());
                Ask::Types
            } else if !self.typed {
                // Nothing is read or written except by the types.
                return;
            } else if !self.queued.is_empty() && !(self.edited && entity_due) {
                let ask = self.queued.pop_front().expect("one queued");
                self.with_its_gesture(ask)
            } else if let Some(find) = self.pending_find.take() {
                match find {
                    FindRequest::Id(id) => Ask::FindId(id),
                    FindRequest::Name {
                        text,
                        after,
                        bad_id_error,
                    } => Ask::Find {
                        text,
                        after,
                        bad_id_error,
                    },
                }
            } else if let (Some(id), true) = (picked, entity_due) {
                self.entity_at = Some(Instant::now());
                Ask::Entity(id)
            } else if let Some(other) = (self.others.iter_mut()).find(|o| due(o.asked, LIST_EVERY))
            {
                // The others picked, as often as the probe.
                other.asked = Some(Instant::now());
                Ask::Entity(other.id)
            } else if let Some(copy) = next_copy {
                Ask::Entity(copy)
            } else if let Some(reveal) = self.reveal_queue.pop_front() {
                Ask::Ancestor(reveal)
            } else if due(self.list_at, LIST_EVERY) {
                self.list_at = Some(Instant::now());
                Ask::Probe
            } else if let Some(tree_ask) = self.next_tree_ask() {
                tree_ask
            } else if self.edits_due {
                self.edits_due = false;
                Ask::Edits
            } else {
                return;
            };
            let request = match self.request(&ask) {
                Some(request) => request,
                // A value that can't be written, as with types not yet read, isn't sent.
                None => return,
            };
            self.edited = ask.edits();
            let connection = self.connection.as_ref().expect("connected");
            if connection.asks.send(request).is_ok() {
                self.sent = Some(ask);
            }
        }

        /// The method and parameters of `ask`. `None` for a set whose value can't be written.
        fn request(&self, ask: &Ask) -> Option<(String, JsonValue)> {
            let names = Names(&self.types);
            let value = |value: &Value| {
                let mut out = String::new();
                json::write(&mut out, value, &names);
                serde_json::from_str::<JsonValue>(&out).ok()
            };
            let apply = |operations: Vec<gg_api::Operation>, gesture: Option<u64>, play: bool| {
                let (Ask::Set { guard, .. } | Ask::Operation { guard, .. }) = ask else {
                    unreachable!("only sets and operations apply");
                };
                let apply = gg_api::Apply {
                    operations,
                    gesture,
                    play,
                    expect: None,
                    if_revision: guard.clone(),
                    preview: false,
                };
                let params = serde_json::to_value(apply).expect("an apply serializes");
                Some(("apply".to_owned(), params))
            };
            let id = |id: &EntityId| id.to_string();
            let capped = self.protocol_children();
            match ask {
                Ask::Discard => None,
                Ask::Types => Some(("types".to_owned(), JsonValue::Null)),
                Ask::Probe => {
                    let params = if self.list_revision != 0 {
                        json!({"skip": 0, "take": 0, "since": self.list_revision})
                    } else {
                        json!({"skip": 0, "take": 0})
                    };
                    Some(("entities".to_owned(), params))
                }
                Ask::Roots { skip, take } => {
                    let mut params = json!({"roots": true, "skip": skip, "take": take});
                    if capped {
                        params["children"] = json!(1);
                    }
                    Some(("entities".to_owned(), params))
                }
                Ask::Children { parent, skip, take } => {
                    let mut params = json!({"parent": id(parent), "skip": skip, "take": take});
                    if capped {
                        params["children"] = json!(1);
                    }
                    Some(("entities".to_owned(), params))
                }
                Ask::Filtered { with, skip, take } => {
                    let mut params = json!({"with": with, "skip": skip, "take": take});
                    if capped {
                        params["children"] = json!(0);
                    }
                    Some(("entities".to_owned(), params))
                }
                Ask::Find { text, .. } => {
                    let mut params = json!({"name": text.to_lowercase(), "skip": 0, "take": PAGE});
                    if capped {
                        params["children"] = json!(0);
                    }
                    Some(("entities".to_owned(), params))
                }
                Ask::FindId(of) => {
                    let mut params = json!({"id": id(of)});
                    if capped {
                        params["children"] = json!(0);
                    }
                    Some(("entity".to_owned(), params))
                }
                Ask::Ancestor(reveal) => {
                    let mut params = json!({"id": id(&reveal.cursor)});
                    if capped {
                        params["children"] = json!(0);
                    }
                    Some(("entity".to_owned(), params))
                }
                Ask::Entity(of) => {
                    let mut params = json!({"id": id(of)});
                    if capped {
                        params["children"] = json!(0);
                    }
                    Some(("entity".to_owned(), params))
                }
                Ask::Edits => Some(("edits".to_owned(), json!({"author": self.client}))),
                &Ask::Set {
                    ref sets,
                    gesture,
                    play,
                    ..
                } => {
                    let sets = sets.iter().map(|Made { id: of, edit, .. }| {
                        Some(gg_api::Operation::Set {
                            id: id(of),
                            component: edit.component.clone(),
                            path: edit.path.clone(),
                            value: value(&edit.value)?,
                        })
                    });
                    // An edit of only the copy has no history to join, and the server refuses a
                    // gesture with `play`.
                    apply(
                        sets.collect::<Option<_>>()?,
                        (!play).then_some(gesture),
                        play,
                    )
                }
                // Of several entities, as one edit.
                &Ask::Operation {
                    command: Command::Delete(ref ids),
                    play,
                    ..
                } => {
                    let deletes = ids
                        .iter()
                        .map(|of| gg_api::Operation::Delete { id: id(of) });
                    apply(deletes.collect(), None, play)
                }
                &Ask::Operation {
                    command: Command::Duplicate(ref ids),
                    play,
                    ..
                } => {
                    let duplicates = ids.iter().map(|of| gg_api::Operation::Duplicate {
                        id: id(of),
                        copies: Vec::new(),
                    });
                    apply(duplicates.collect(), None, play)
                }
                &Ask::Operation {
                    command: Command::Paste(ref ids, ref component, ref pasted),
                    play,
                    ..
                } => {
                    let pasted = value(pasted)?;
                    let sets = ids.iter().map(|of| gg_api::Operation::Set {
                        id: id(of),
                        component: component.clone(),
                        path: String::new(),
                        value: pasted.clone(),
                    });
                    apply(sets.collect(), None, play)
                }
                &Ask::Operation {
                    ref command, play, ..
                } => {
                    let operation = match command {
                        Command::Create { parent, components } => gg_api::Operation::Create {
                            id: None,
                            parent: parent.as_ref().map(id),
                            components: components
                                .iter()
                                .map(|(name, given)| Some((name.to_string(), value(given)?)))
                                .collect::<Option<_>>()?,
                        },
                        // The game's own default.
                        Command::Add(of, component, _) => gg_api::Operation::Add {
                            id: id(of),
                            component: component.clone(),
                            value: None,
                        },
                        Command::Remove(of, component) => gg_api::Operation::Remove {
                            id: id(of),
                            component: component.clone(),
                        },
                        Command::Revert(of, component, path) => gg_api::Operation::Revert {
                            id: id(of),
                            component: component.clone(),
                            path: path.clone(),
                        },
                        Command::Unlink(of) => gg_api::Operation::Unlink { id: id(of) },
                        Command::Reparent(of, parent) => gg_api::Operation::Reparent {
                            id: id(of),
                            parent: parent.as_ref().map(id),
                            in_place: true,
                        },
                        // A set of the name it has, by the cache, or an add of one.
                        Command::Rename(of, name) => match self.name(*of) {
                            Some(_) => gg_api::Operation::Set {
                                id: id(of),
                                component: "Name".to_owned(),
                                path: "0".to_owned(),
                                value: value(&Value::String(name.clone()))?,
                            },
                            None => gg_api::Operation::Add {
                                id: id(of),
                                component: "Name".to_owned(),
                                value: Some(value(&Name(name.clone()).to_value())?),
                            },
                        },
                        Command::Delete(_) | Command::Duplicate(_) | Command::Paste(..) => {
                            unreachable!("matched above")
                        }
                    };
                    apply(vec![operation], None, play)
                }
                Ask::Step {
                    step: Step::Undo, ..
                } => Some(("undo".to_owned(), JsonValue::Null)),
                Ask::Step {
                    step: Step::Redo, ..
                } => Some(("redo".to_owned(), JsonValue::Null)),
                Ask::Step {
                    step: Step::ForceUndo,
                    ..
                } => Some(("undo".to_owned(), json!({"force": true}))),
                Ask::Step {
                    step: Step::ForceRedo,
                    ..
                } => Some(("redo".to_owned(), json!({"force": true}))),
                Ask::SavePrefab(of) => Some(("save_prefab".to_owned(), json!({"id": id(of)}))),
            }
        }

        /// Says `message`, of code `code`, as why a read of kind `of` failed.
        ///
        /// The message stays until a read of that kind doesn't fail. It is logged when new.
        fn trouble(&mut self, of: Of, code: &str, message: String) {
            let kept = &mut self.troubles[of as usize];
            if kept.as_ref() != Some(&message) {
                warn!(code, "{message}");
                *kept = Some(message);
            }
        }

        fn parent(&self, id: EntityId) -> Option<EntityId> {
            match &self.picked {
                Some((of, Some(entity))) if *of == id => entity.parent,
                _ => self.tree.nodes.get(&id)?.parent,
            }
        }
    }

    impl Inspected for Remote {
        fn types(&self) -> &Types {
            &self.types
        }

        fn component_types(&self) -> Box<dyn Iterator<Item = &str> + '_> {
            Box::new(self.components.iter().map(|(name, _)| name.as_str()))
        }

        /// Whether `id` is alive, by the picked entity's answer or the lazy cache.
        ///
        /// Unvisited entities outside the fetched slices return `None` (unknown) rather than
        /// `Some(false)` so picks by ID wait for an `entity` check instead of being dropped.
        fn alive(&self, id: EntityId) -> Option<bool> {
            match &self.picked {
                Some((of, entity)) if *of == id => Some(entity.is_some()),
                _ if self.tree.dead.contains(&id) => Some(false),
                _ if self
                    .tree
                    .nodes
                    .get(&id)
                    .is_some_and(|node| node.seen_gen >= self.tree.fetch_gen) =>
                {
                    Some(true)
                }
                _ => None,
            }
        }

        fn name(&self, id: EntityId) -> Option<String> {
            match &self.picked {
                Some((of, Some(entity))) if *of == id => entity.name.clone(),
                _ => self.tree.nodes.get(&id)?.name.clone(),
            }
        }

        fn parent(&self, id: EntityId) -> Option<EntityId> {
            Remote::parent(self, id)
        }

        fn children(&self, id: EntityId) -> Box<dyn Iterator<Item = EntityId> + '_> {
            if let Some(node) = self.tree.nodes.get(&id) {
                return Box::new(node.children.iter().copied());
            }
            if let Some((of, Some(entity))) = &self.picked
                && *of == id
            {
                return Box::new(entity.children.iter().copied());
            }
            Box::new(std::iter::empty())
        }

        fn has_children(&self, id: EntityId) -> bool {
            if let Some(node) = self.tree.nodes.get(&id) {
                return node.has_children || !node.children.is_empty();
            }
            if let Some((of, Some(entity))) = &self.picked
                && *of == id
            {
                return entity.has_children || !entity.children.is_empty();
            }
            false
        }

        fn children_known(&self, id: EntityId) -> bool {
            self.tree
                .nodes
                .get(&id)
                .is_some_and(|node| node.children_loaded)
        }

        fn searches_locally(&self) -> bool {
            false
        }

        fn components(&self, id: EntityId) -> Vec<&str> {
            if let Some((of, Some(entity))) = &self.picked
                && *of == id
            {
                return entity.components.iter().map(String::as_str).collect();
            }
            self.tree
                .nodes
                .get(&id)
                .map(|node| node.components.iter().map(String::as_str).collect())
                .unwrap_or_default()
        }

        fn component(&self, id: EntityId, name: &str) -> Option<Result<Cow<'_, Value>, String>> {
            let Some((of, Some(entity))) = &self.picked else {
                return None;
            };
            if *of != id {
                return None;
            }
            let at = entity.components.iter().position(|of| of == name)?;
            let value = entity.values.get(at)?;
            Some(value.as_ref().map(Cow::Borrowed).map_err(Clone::clone))
        }

        fn default_of(&self, name: &str) -> Result<Value, String> {
            match self.components.iter().find(|(of, _)| of == name) {
                Some((_, default)) => default.clone(),
                None => Err(format!("the game has no component type `{name}`")),
            }
        }

        fn count(&self, with: Option<&str>) -> Result<usize, String> {
            if let Some(with) = with {
                if !self.components.iter().any(|(name, _)| name == with) {
                    return Err(format!("the game has no component type `{with}`"));
                }
                return Ok(if self.tree.filtered_with.as_deref() == Some(with) {
                    self.tree.filtered.total
                } else {
                    0
                });
            }
            Ok(self.tree.total)
        }

        fn page(&self, with: Option<&str>, rows: Range<usize>) -> Vec<EntityId> {
            if let Some(with) = with {
                if self.tree.filtered_with.as_deref() == Some(with) {
                    return self.tree.filtered.page(rows);
                }
                return Vec::new();
            }
            self.tree.roots.page(rows)
        }

        fn roots(&self) -> usize {
            self.tree.roots.total
        }

        fn roots_page(&self, at: Range<usize>) -> Vec<EntityId> {
            self.tree.roots.page(at)
        }

        fn root_index(&self, id: EntityId) -> Option<usize> {
            self.tree.root_at.get(&id).copied()
        }

        fn entity_label(&self, value: &Value) -> String {
            match value {
                Value::String(id) => id.clone(),
                _ => "none".to_owned(),
            }
        }

        fn asset_label(&self, value: &Value) -> String {
            match value {
                // Its path for an ID the link named, or else its name, ID or path, as the game's
                // values give it.
                Value::String(name) => self.paths.get(name).unwrap_or(name).clone(),
                _ => "none".to_owned(),
            }
        }

        /// The instance as the last read of the picked entity gave it, while it's picked.
        fn instance(&self, id: EntityId) -> Option<Cow<'_, gg_api::Instanced>> {
            match &self.picked {
                Some((of, Some(entity))) if *of == id => {
                    entity.instance.as_ref().map(Cow::Borrowed)
                }
                _ => None,
            }
        }

        fn saves_prefabs(&self) -> bool {
            true
        }

        fn waiting(&self) -> Option<&str> {
            let reading = !(self.typed && self.tree.read);
            let state = self.state.as_deref();
            let trouble = self.troubles.iter().flatten().next().map(String::as_str);
            state.or(trouble).or(reading.then_some(READING))
        }
    }

    fn push_bounded<T>(stack: &mut VecDeque<T>, item: T) {
        if stack.len() >= SHADOW_CAP {
            stack.pop_front();
        }
        stack.push_back(item);
    }

    /// Reads the value at `path` inside a reflected component `Value` (for capturing shadow
    /// pre-edit values).
    fn read_path_value(root: &Value, path: &str) -> Option<Value> {
        if path.is_empty() {
            return Some(root.clone());
        }
        let mut cur = root;
        let mut rest = path;
        while !rest.is_empty() {
            while let Value::Option(Some(inner)) = cur {
                cur = inner;
            }
            if let Some(after_bracket) = rest.strip_prefix('[') {
                let close = after_bracket.find(']')?;
                let index: usize = after_bracket[..close].parse().ok()?;
                let Value::List(items) = cur else {
                    return None;
                };
                cur = items.get(index)?;
                rest = &after_bracket[close + 1..];
                if let Some(next) = rest.strip_prefix('.') {
                    rest = next;
                }
                continue;
            }
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let seg = &rest[..end];
            rest = &rest[end..];
            if let Some(next) = rest.strip_prefix('.') {
                rest = next;
            }
            match cur {
                Value::Struct(fields) => {
                    let (_, field) = fields.iter().find(|(name, _)| name.as_ref() == seg)?;
                    cur = field;
                }
                Value::Variant(active, fields) => {
                    if active.as_ref() != seg {
                        return None;
                    }
                    let field_end = rest.find(['.', '[']).unwrap_or(rest.len());
                    let field_seg = &rest[..field_end];
                    rest = &rest[field_end..];
                    if let Some(next) = rest.strip_prefix('.') {
                        rest = next;
                    }
                    let (_, field) = fields.iter().find(|(name, _)| name.as_ref() == field_seg)?;
                    cur = field;
                }
                Value::Vec2(v) if rest.is_empty() => {
                    return Some(Value::F32(match seg {
                        "x" => v.x,
                        "y" => v.y,
                        _ => return None,
                    }));
                }
                Value::Vec3(v) if rest.is_empty() => {
                    return Some(Value::F32(match seg {
                        "x" => v.x,
                        "y" => v.y,
                        "z" => v.z,
                        _ => return None,
                    }));
                }
                Value::Vec4(v) if rest.is_empty() => {
                    return Some(Value::F32(match seg {
                        "x" => v.x,
                        "y" => v.y,
                        "z" => v.z,
                        "w" => v.w,
                        _ => return None,
                    }));
                }
                Value::DVec3(v) if rest.is_empty() => {
                    return Some(Value::F64(match seg {
                        "x" => v.x,
                        "y" => v.y,
                        "z" => v.z,
                        _ => return None,
                    }));
                }
                Value::Quat(q) if rest.is_empty() => {
                    if !q.is_finite() || !q.is_normalized() {
                        return None;
                    }
                    let [x, y, z] = math::angles_of(*q);
                    return Some(Value::F32(match seg {
                        "x" => x,
                        "y" => y,
                        "z" => z,
                        _ => return None,
                    }));
                }
                _ => return None,
            }
        }
        Some(cur.clone())
    }

    /// What a field that holds `now` holds once a step sets `value` back there, over a set of
    /// `angle` if it was of one. A turn made since that set stays, as in the game.
    fn set_back(angle: Option<Angle>, now: Option<&Value>, value: &Value) -> Value {
        match (angle, now, value) {
            (Some(angle), Some(&Value::Quat(now)), &Value::Quat(before)) => {
                Value::Quat(angle.back(now, before))
            }
            _ => value.clone(),
        }
    }

    /// Applies one waiting edit `(path, new_value)` in place onto a component `Value` so
    /// sequential edits capture the exact up-to-date `before` value.
    fn apply_edit_to_value(root: &mut Value, path: &str, new_value: &Value) {
        if path.is_empty() {
            *root = new_value.clone();
            return;
        }
        let mut cur = root;
        let mut rest = path;
        while !rest.is_empty() {
            while let Value::Option(Some(inner)) = cur {
                cur = inner;
            }
            if let Some(after_bracket) = rest.strip_prefix('[') {
                let Some(close) = after_bracket.find(']') else {
                    return;
                };
                let Ok(index) = after_bracket[..close].parse::<usize>() else {
                    return;
                };
                let Value::List(items) = cur else {
                    return;
                };
                let Some(item) = items.get_mut(index) else {
                    return;
                };
                cur = item;
                rest = &after_bracket[close + 1..];
                if let Some(next) = rest.strip_prefix('.') {
                    rest = next;
                }
                continue;
            }
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let seg = &rest[..end];
            rest = &rest[end..];
            if let Some(next) = rest.strip_prefix('.') {
                rest = next;
            }
            match cur {
                Value::Struct(fields) => {
                    let Some((_, field)) = fields.iter_mut().find(|(name, _)| name.as_ref() == seg)
                    else {
                        return;
                    };
                    cur = field;
                }
                Value::Variant(active, fields) => {
                    if active.as_ref() != seg {
                        return;
                    }
                    let field_end = rest.find(['.', '[']).unwrap_or(rest.len());
                    let field_seg = &rest[..field_end];
                    rest = &rest[field_end..];
                    if let Some(next) = rest.strip_prefix('.') {
                        rest = next;
                    }
                    let Some((_, field)) = fields
                        .iter_mut()
                        .find(|(name, _)| name.as_ref() == field_seg)
                    else {
                        return;
                    };
                    cur = field;
                }
                Value::Vec2(v) if rest.is_empty() => {
                    if let Value::F32(val) = *new_value {
                        match seg {
                            "x" => v.x = val,
                            "y" => v.y = val,
                            _ => {}
                        }
                    }
                    return;
                }
                Value::Vec3(v) if rest.is_empty() => {
                    if let Value::F32(val) = *new_value {
                        match seg {
                            "x" => v.x = val,
                            "y" => v.y = val,
                            "z" => v.z = val,
                            _ => {}
                        }
                    }
                    return;
                }
                Value::Vec4(v) if rest.is_empty() => {
                    if let Value::F32(val) = *new_value {
                        match seg {
                            "x" => v.x = val,
                            "y" => v.y = val,
                            "z" => v.z = val,
                            "w" => v.w = val,
                            _ => {}
                        }
                    }
                    return;
                }
                Value::DVec3(v) if rest.is_empty() => {
                    if let Value::F64(val) = *new_value {
                        match seg {
                            "x" => v.x = val,
                            "y" => v.y = val,
                            "z" => v.z = val,
                            _ => {}
                        }
                    }
                    return;
                }
                Value::Quat(q) if rest.is_empty() => {
                    if let Value::F32(angle) = *new_value
                        && angle.is_finite()
                        && q.is_finite()
                        && q.is_normalized()
                    {
                        let axis = match seg {
                            "x" => 0,
                            "y" => 1,
                            "z" => 2,
                            _ => return,
                        };
                        *q = math::with_angle(*q, axis, angle);
                    }
                    return;
                }
                _ => return,
            }
        }
        *cur = new_value.clone();
    }

    /// What the panels say while no game serves, while its world is first read, and once the
    /// connection has closed.
    const NOT_SERVING: &str = "Waiting for the game to serve";
    const READING: &str = "Reading the game's world";
    const CLOSED: &str = "The connection to the game closed";

    /// Connects to the game `session` names as client `client`, on a thread of its own.
    ///
    /// The thread sends each request in turn and passes each answer on. It stops when the
    /// connection breaks or its listener goes.
    fn connect(session: Session, client: String) -> Connection {
        let (asks, asked) = mpsc::channel::<(String, JsonValue)>();
        let (hear, heard) = mpsc::channel();
        let talking = move || {
            let mut connection = match Client::connect(&session, &client, CONNECT) {
                Ok(connection) => connection,
                Err(failure) => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the inspector may have dropped the connection already"
                    )]
                    let _ = hear.send(Heard::Failed(failure));
                    return;
                }
            };
            if let Err(failure) = connection.set_timeout(None) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the inspector may have dropped the connection already"
                )]
                let _ = hear.send(Heard::Failed(failure));
                return;
            }
            let protocol = connection.welcome().protocol;
            if hear.send(Heard::Connected(protocol)).is_err() {
                return;
            }
            for (method, params) in asked {
                let answer = connection.call(&method, params);
                let answer = answer.map(|result| result.get().to_owned());
                if hear.send(Heard::Answer(answer)).is_err() {
                    return;
                }
            }
        };
        // A thread that doesn't start drops its sender. The Inspector treats that as the
        // connection closed.
        let thread = thread::Builder::new()
            .name("gg-inspector".to_owned())
            .spawn(talking);
        if let Err(error) = thread {
            warn!(
                code = gg_api::codes::API_CONNECT.as_str(),
                "Can't start the Inspector's connection: {error}"
            );
        }
        Connection { asks, heard }
    }

    /// The global transform `space` of an `entity` answer gives.
    ///
    /// Its floats are read like `names` reads values. `None` unless `space` gives a finite global
    /// transform.
    fn space_of(space: &JsonValue, names: &Names) -> Option<GlobalTransform> {
        let matrix = space.get("matrix")?;
        let matrix = json::read(matrix, &Type::Array(Box::new(Type::F64), 16), names).ok()?;
        let Value::List(columns) = matrix else {
            return None;
        };
        let floats = columns.iter().map(|value| match *value {
            Value::F64(x) => Some(x),
            _ => None,
        });
        let floats: Vec<f64> = floats.collect::<Option<_>>()?;
        let matrix = DAffine3::from_mat4(DMat4::from_cols_slice(&floats));
        let rotation = json::read(space.get("rotation")?, &Type::Quat, names).ok()?;
        let Value::Quat(rotation) = rotation else {
            return None;
        };
        let finite = matrix.is_finite() && rotation.is_finite();
        finite.then_some(GlobalTransform { matrix, rotation })
    }

    /// `json`, an answer's result, as a `T`.
    ///
    /// Fails with `api.protocol` if it isn't one.
    fn read<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, Failure> {
        serde_json::from_str(json).map_err(|error| {
            Failure::new(
                gg_api::codes::API_PROTOCOL,
                format!("an answer that isn't one: {error}"),
            )
        })
    }

    #[cfg(test)]
    mod tests {
        use gg_core::math::{EulerRot, Quat};

        use super::*;

        fn id(n: u64) -> EntityId {
            format!("{n:016x}").parse().expect("an ID")
        }

        fn observed(scene: u64, revision: &str) -> gg_api::Observation {
            gg_api::Observation {
                run: 1,
                world: gg_api::WorldKind::Stopped,
                generation: scene,
                scene_generation: scene,
                scene: Some("scenes/main.ron".to_owned()),
                ticks: 0,
                code: 0,
                authored: 0,
                revision: revision.to_owned(),
                guarded: true,
                reload: None,
                viewport: 0,
                frame: None,
            }
        }

        #[test]
        fn a_drag_follows_its_own_receipts_but_stops_at_another_authors_edit() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);
            inspector.pick(a);
            let read = |revision, x| {
                Ok(json!({
                    "name": null, "parent": null, "children": [],
                    "components": {"Transform": {
                        "translation": [x,2,3], "rotation": [0,0,0,1], "scale": [1,1,1]
                    }},
                    "observation": observed(1, revision),
                })
                .to_string())
            };
            let drag = |remote: &mut Remote, x| {
                remote.set(
                    a,
                    Edit {
                        component: "Transform".to_owned(),
                        path: "translation.x".to_owned(),
                        value: Value::F64(x),
                    },
                    Gesture::Panels,
                )
            };
            let next = |remote: &mut Remote, guard: &str| {
                let ask = remote.queued.pop_front().expect("drag");
                let (_, params) = remote.request(&ask).expect("apply");
                assert_eq!(params["if_revision"], guard);
                ask
            };
            remote.entity(a, read("first", 1), Some(a));
            drag(&mut remote, 2.0);
            let first = next(&mut remote, "first");
            drag(&mut remote, 3.0);
            let receipt = json!({"ticks":0,"entities":[],"change":{
                "before":"first","revision":"mine","target":"current","preview":false,
                "author":"editor","unsaved":true
            }});
            remote.answer(first, Ok(receipt.to_string()), &mut inspector);
            // The next motion still belongs to this drag, even if the panel saw new values.
            remote.entity(a, read("theirs", 9), Some(a));
            let second = next(&mut remote, "mine");
            drag(&mut remote, 4.0);
            let pending = remote.queued.front().expect("still dragging");
            assert_eq!(
                remote.request(pending).expect("apply").1["if_revision"],
                "mine"
            );
            let conflict = Failure::new(crate::codes::API_STALE_REVISION, "Read again");
            remote.answer(second, Err(conflict), &mut inspector);
            drag(&mut remote, 5.0);
            assert!(remote.queued.is_empty() && remote.waiting.is_empty());
            assert_eq!(inspector.refusals[0].message, "Read again");
            remote.end(Gesture::Panels);
            drag(&mut remote, 10.0);
            next(&mut remote, "theirs");
        }

        #[test]
        fn reopening_the_same_scene_forgets_picks_and_pending_edits_but_play_keeps_them() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let link = inspector.link();
            let mut status = observed(1, "first");
            link.observe(&status);
            remote.update(&mut inspector);
            inspector.pick(id(1));
            remote.operation(Command::Delete(vec![id(1)]), inspector.picked);
            status.world = gg_api::WorldKind::Play;
            status.generation = 2;
            status.revision = "copy".to_owned();
            link.observe(&status);
            remote.update(&mut inspector);
            assert_eq!(inspector.picked, Some(id(1)));
            let pending = remote.queued.front().expect("delete");
            assert_eq!(
                remote.request(pending).expect("apply").1["if_revision"],
                "first"
            );
            link.observe(&observed(3, "reopened"));
            remote.update(&mut inspector);
            assert_eq!(inspector.picked, None);
            assert!(remote.queued.is_empty());
            assert!(inspector.not_done.is_some());
        }

        /// A page of entities, each with its parent and children by number, as `entities` answers.
        fn page(total: usize, entities: &[(u64, Option<u64>, &[u64])]) -> Result<String, Failure> {
            let listed = entities
                .iter()
                .map(|&(n, parent, children)| gg_api::Listed {
                    id: id(n).to_string(),
                    name: None,
                    parent: parent.map(|parent| id(parent).to_string()),
                    children: children
                        .iter()
                        .map(|&child| id(child).to_string())
                        .collect(),
                    children_more: 0,
                    components: Vec::new(),
                    fields: serde_json::Map::new(),
                });
            let list = gg_api::EntityList {
                total,
                entities: listed.collect(),
                types: 0,
                revision: 0,
                unchanged: false,
            };
            Ok(serde_json::to_string(&list).expect("a list serializes"))
        }

        fn probe_json(
            total: usize,
            types: u64,
            revision: u64,
            unchanged: bool,
        ) -> Result<String, Failure> {
            let list = gg_api::EntityList {
                total,
                entities: Vec::new(),
                types,
                revision,
                unchanged,
            };
            Ok(serde_json::to_string(&list).expect("a probe serializes"))
        }

        /// The panels say why no game shows, when the caller gives a reason.
        ///
        /// They say it until a game is reached, or the Inspector is left without one.
        #[test]
        fn the_panels_say_why_no_game_shows_where_told() {
            let mut inspector = Inspector::remote("test");
            let mut remote = inspector.remote.take().expect("remote");
            assert_eq!(remote.waiting(), Some(NOT_SERVING));
            inspector.link().unreachable("No project is open");
            remote.update(&mut inspector);
            assert_eq!(remote.waiting(), Some("No project is open"));
            inspector.link().reach(None);
            remote.update(&mut inspector);
            assert_eq!(remote.waiting(), Some(NOT_SERVING));
        }

        /// An asset a value holds by ID shows as the path the link named for that ID.
        ///
        /// An ID the link didn't name, and a path, show as the value holds them. Another game
        /// reached forgets the paths.
        #[test]
        fn an_asset_shows_by_the_path_the_link_named_for_its_id() {
            let mut inspector = Inspector::remote("test");
            let mut remote = inspector.remote.take().expect("remote");
            let link = inspector.link();
            let id = "55bcfa88ac30e5a5";
            let label =
                |remote: &Remote, name: &str| remote.asset_label(&Value::String(name.into()));
            assert_eq!(label(&remote, id), id, "not named yet");
            let paths = HashMap::from([(id.to_owned(), "textures/rock.png".to_owned())]);
            link.name_assets(paths);
            remote.update(&mut inspector);
            assert_eq!(label(&remote, id), "textures/rock.png");
            assert_eq!(label(&remote, "6f3c9a1e07b2d846"), "6f3c9a1e07b2d846");
            assert_eq!(label(&remote, "textures/moss.png"), "textures/moss.png");
            link.reach(None);
            remote.update(&mut inspector);
            assert_eq!(label(&remote, id), id, "of the game before");
        }

        /// Expanded parent children read across multiple pages are deduplicated and committed
        /// atomically once all pages arrive (zero flicker).
        #[test]
        fn children_read_in_pages_deduplicate_and_commit_atomically() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(9);
            remote.probed(probe_json(4, 0, 1, false));
            remote.roots_answered(0, page(1, &[(1, None, &[2])]));
            // Page 0 of parent 1's 3 children arrives: not committed yet.
            remote.children_answered(id(1), 0, page(3, &[(2, Some(1), &[]), (3, Some(1), &[])]));
            assert!(remote.reading_children.is_some());
            // Page 1 overlaps entity 3 and finishes with entity 4.
            remote.children_answered(id(1), 2, page(4, &[(3, Some(1), &[]), (4, Some(1), &[])]));
            assert!(remote.reading_children.is_none());
            assert!(remote.children_known(id(1)));
            assert_eq!(
                remote.children(id(1)).collect::<Vec<_>>(),
                [id(2), id(3), id(4)]
            );
        }

        /// A probe of another revision of the types has the types asked for again.
        #[test]
        fn a_probe_of_another_revision_of_the_types_has_them_asked_for_again() {
            let mut remote = Remote::new("editor");
            (remote.typed, remote.types_due, remote.revision) = (true, false, 7);
            remote.probed(probe_json(1, 7, 1, false));
            assert!(!remote.types_due);
            remote.probed(probe_json(1, 8, 2, false));
            assert!(remote.types_due);
        }

        /// Probe polls send O(1) `skip: 0, take: 0, since`, short-circuit without refetching
        /// slices when `unchanged: true`, and invalidate lazily when revision advances.
        #[test]
        fn probe_short_circuits_and_lazy_fetches_visible_roots_and_expanded_children() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(9);
            // Initial probe omits `since`.
            assert_eq!(
                remote.request(&Ask::Probe),
                Some(("entities".to_owned(), json!({"skip": 0, "take": 0})))
            );

            // Probe reports revision 5 and 2 roots (total 3 entities).
            remote.probed(probe_json(3, 0, 5, false));
            assert_eq!(remote.list_revision, 5);
            assert_eq!(remote.count(None), Ok(3));
            assert_eq!(
                remote.request(&Ask::Probe),
                Some((
                    "entities".to_owned(),
                    json!({"skip": 0, "take": 0, "since": 5})
                ))
            );
            // Next lazy tree ask fetches the visible roots slice with `children: 1`.
            let next = remote.next_tree_ask().expect("needs roots");
            assert_eq!(
                remote.request(&next),
                Some((
                    "entities".to_owned(),
                    json!({"roots": true, "skip": 0, "take": WINDOW, "children": 1})
                ))
            );
            // Server answers 2 roots, root 1 has 2 children (`children: [3]`, `children_more: 1`).
            let root1 = gg_api::Listed {
                id: id(1).to_string(),
                name: Some("RootA".to_owned()),
                parent: None,
                children: vec![id(3).to_string()],
                children_more: 1,
                components: Vec::new(),
                fields: serde_json::Map::new(),
            };
            let root2 = gg_api::Listed {
                id: id(2).to_string(),
                name: Some("RootB".to_owned()),
                parent: None,
                children: Vec::new(),
                children_more: 0,
                components: Vec::new(),
                fields: serde_json::Map::new(),
            };
            let roots_res = gg_api::EntityList {
                total: 2,
                entities: vec![root1, root2],
                types: 0,
                revision: 5,
                unchanged: false,
            };
            remote.roots_answered(0, Ok(serde_json::to_string(&roots_res).expect("json")));
            assert_eq!(remote.roots(), 2);
            assert_eq!(remote.roots_page(0..2), [id(1), id(2)]);
            assert!(remote.has_children(id(1)));
            assert!(!remote.children_known(id(1)));
            assert!(!remote.has_children(id(2)));
            assert!(remote.children_known(id(2)));
            // Nothing expanded -> no further tree asks!
            assert!(remote.next_tree_ask().is_none());

            // Unchanged probe keeps fetch_gen steady and queues zero slice fetches or `edits`.
            remote.edits_due = false;
            remote.probed(probe_json(3, 0, 5, true));
            assert!(remote.next_tree_ask().is_none());
            assert!(!remote.edits_due);

            // Expanding root 1 triggers `Ask::Children` for root 1 only.
            remote.expanded = vec![id(1)];
            let child_ask = remote.next_tree_ask().expect("needs children of 1");
            assert_eq!(
                remote.request(&child_ask),
                Some((
                    "entities".to_owned(),
                    json!({"parent": id(1).to_string(), "skip": 0, "take": CHILDREN_PAGE, "children": 1})
                ))
            );
            remote.children_answered(id(1), 0, page(2, &[(3, Some(1), &[]), (4, Some(1), &[])]));
            assert_eq!(remote.children(id(1)).collect::<Vec<_>>(), [id(3), id(4)]);
            assert!(remote.next_tree_ask().is_none());

            // Revision bump invalidates lazily while keeping cached roots/children visible (no flicker).
            remote.probed(probe_json(3, 0, 6, false));
            assert_eq!(remote.roots_page(0..2), [id(1), id(2)]);
            assert_eq!(remote.children(id(1)).collect::<Vec<_>>(), [id(3), id(4)]);
            assert!(matches!(remote.next_tree_ask(), Some(Ask::Roots { .. })));
        }

        /// Remote Find by name (wrapping), Find by ID, and iterative `Ask::Ancestor` reveal expand
        /// unloaded hierarchies without ever fetching the full world.
        #[test]
        fn remote_find_and_ancestor_reveal_expand_unloaded_hierarchy() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(9);
            let mut inspector = Inspector::default();

            // Find by name returns 2 matches; pressing Find wraps after `after`.
            let ask = Ask::Find {
                text: "lamp".to_owned(),
                after: Some(id(10)),
                bad_id_error: "bad id".to_owned(),
            };
            assert_eq!(
                remote.request(&ask),
                Some((
                    "entities".to_owned(),
                    json!({"name": "lamp", "skip": 0, "take": PAGE, "children": 0})
                ))
            );
            remote.answer(
                ask,
                page(2, &[(10, Some(2), &[]), (11, Some(3), &[])]),
                &mut inspector,
            );
            assert_eq!(inspector.picked, Some(id(11)));
            assert_eq!(inspector.expanded, HashSet::from([id(3)]));
            // Parent 3 wasn't cached yet -> queued an `Ask::Ancestor` reveal for 3!
            let reveal = remote.reveal_queue.pop_front().expect("ancestor reveal");
            assert_eq!(reveal.cursor, id(3));
            let parent3 = format!(
                r#"{{"name":"Mid","parent":"{}","children":[],"components":{{}}}}"#,
                id(1)
            );
            remote.answer(Ask::Ancestor(reveal), Ok(parent3), &mut inspector);
            assert_eq!(inspector.expanded, HashSet::from([id(3), id(1)]));
            // Parent 1 wasn't cached -> next hop queries 1 (root).
            let reveal_root = remote.reveal_queue.pop_front().expect("root reveal");
            assert_eq!(reveal_root.cursor, id(1));
            let root1 = r#"{"name":"Top","parent":null,"children":[],"components":{}}"#;
            remote.answer(
                Ask::Ancestor(reveal_root),
                Ok(root1.to_owned()),
                &mut inspector,
            );
            assert!(remote.reveal_queue.is_empty());

            // Find by ID when missing reports not_found.
            remote.answer(
                Ask::FindId(id(99)),
                Err(Failure::new(gg_world::codes::ECS_NO_ENTITY, "gone")),
                &mut inspector,
            );
            assert_eq!(
                inspector.not_found.as_deref(),
                Some(format!("no entity has ID {}", id(99)).as_str())
            );
        }

        /// Component-filtered view fetches only the visible window (`Ask::Filtered`).
        #[test]
        fn remote_filtered_slice_fetches_only_visible_window() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(9);
            remote.components = vec![("Light".to_owned(), Ok(Value::Struct(Vec::new())))];
            remote.probed(probe_json(500, 0, 1, false));
            remote.view = EntitiesView {
                with: Some("Light".to_owned()),
                window: 100..356,
            };
            let ask = remote.next_tree_ask().expect("filtered ask");
            assert_eq!(
                remote.request(&ask),
                Some((
                    "entities".to_owned(),
                    json!({"with": "Light", "skip": 100, "take": 256, "children": 0})
                ))
            );
            remote.filtered_answered("Light", 100, page(102, &[(10, None, &[]), (11, None, &[])]));
            assert_eq!(remote.count(Some("Light")), Ok(102));
            assert_eq!(remote.page(Some("Light"), 100..102), [id(10), id(11)]);
            // Scrolling before the cached `skip` never shifts indices.
            assert_eq!(remote.page(Some("Light"), 50..60), []);
            assert!(remote.next_tree_ask().is_none());
        }

        /// Protocol < 9 omits `children` on all `entities` and `entity` requests; protocol >= 9
        /// sends `children: 1` for roots/children and `children: 0` for filtered/find/entity.
        #[test]
        fn protocol_9_caps_children_and_older_protocol_omits_it() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(8);
            assert_eq!(
                remote.request(&Ask::Roots { skip: 0, take: 256 }),
                Some((
                    "entities".to_owned(),
                    json!({"roots": true, "skip": 0, "take": 256})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Children {
                    parent: id(1),
                    skip: 0,
                    take: CHILDREN_PAGE
                }),
                Some((
                    "entities".to_owned(),
                    json!({"parent": id(1).to_string(), "skip": 0, "take": CHILDREN_PAGE})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Filtered {
                    with: "Light".to_owned(),
                    skip: 0,
                    take: 256
                }),
                Some((
                    "entities".to_owned(),
                    json!({"with": "Light", "skip": 0, "take": 256})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Entity(id(1))),
                Some(("entity".to_owned(), json!({"id": id(1).to_string()})))
            );

            remote.protocol = Some(9);
            assert_eq!(
                remote.request(&Ask::Roots { skip: 0, take: 256 }),
                Some((
                    "entities".to_owned(),
                    json!({"roots": true, "skip": 0, "take": 256, "children": 1})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Filtered {
                    with: "Light".to_owned(),
                    skip: 0,
                    take: 256
                }),
                Some((
                    "entities".to_owned(),
                    json!({"with": "Light", "skip": 0, "take": 256, "children": 0})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Entity(id(1))),
                Some((
                    "entity".to_owned(),
                    json!({"id": id(1).to_string(), "children": 0})
                ))
            );
        }

        /// Remote `waited` applies single-axis ZYX Euler rotation edits in radians.
        #[test]
        fn remote_waited_applies_single_axis_euler_rotation_edits() {
            let mut remote = Remote::new("editor");
            let a = id(1);
            let start = Quat::from_euler(EulerRot::ZYX, 0.4, -0.2, 0.1).normalize();
            let placed = Placement {
                id: a,
                local: Transform {
                    rotation: start,
                    ..Transform::IDENTITY
                },
                space: GlobalTransform::IDENTITY,
                bounds: None,
                node: false,
                generation: 0,
            };
            remote.waiting.push(Waiting {
                number: 1,
                id: a,
                edit: Edit {
                    component: "Transform".to_owned(),
                    path: "rotation.y".to_owned(),
                    value: Value::F32(0.5),
                },
                applied: false,
            });
            let after = remote.waited(placed);
            let (z, y, x) = after.local.rotation.to_euler(EulerRot::ZYX);
            assert!((x - 0.1).abs() < 1e-5, "{x}");
            assert!((y - 0.5).abs() < 1e-5, "{y}");
            assert!((z - 0.4).abs() < 1e-5, "{z}");
        }

        /// The editor's panels on a game with one entity, whose edits the game's log takes.
        struct Driven {
            inspector: Inspector,
            remote: Remote,
            world: crate::World,
            log: crate::ecs::Log,
            /// The gesture whose sets the log's last edit takes.
            gesture: u64,
            a: EntityId,
            ctx: egui::Context,
            frames: u32,
        }

        impl Driven {
            fn new(rotation: Quat) -> Self {
                let mut world = crate::World::default();
                let transform = Transform {
                    rotation,
                    ..Transform::IDENTITY
                };
                let entity = world.spawn(transform);
                let a = world.id(entity).expect("alive");
                let mut inspector = Inspector::remote("editor");
                let mut remote = inspector.remote.take().expect("remote");
                remote.types = crate::Context::seeded(0).world().types().clone();
                (remote.typed, remote.state) = (true, None);
                remote.probed(probe_json(1, 0, 1, false));
                inspector.pick(a);
                remote.update(&mut inspector);
                let mut driven = Self {
                    inspector,
                    remote,
                    world,
                    log: crate::ecs::Log::default(),
                    gesture: 0,
                    a,
                    ctx: crate::egui_context(),
                    frames: 0,
                };
                driven.answers(Quat::IDENTITY);
                driven
            }

            /// Draws the panel with `events` and returns its texts.
            fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
                self.frames += 1;
                let screen = egui::vec2(800.0, 2000.0);
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
                    time: Some(f64::from(self.frames) * 0.1),
                    events,
                    ..egui::RawInput::default()
                };
                let (inspector, remote) = (&mut self.inspector, &mut self.remote);
                let mut output = self.ctx.run_ui(input, |ui| {
                    let mut pass = Pass::default();
                    inspector.follow(remote);
                    let pending = remote.pending(inspector.picked);
                    inspector.inspect(remote, ui, &mut pass, &pending, Play::Stopped);
                    remote.send(pass, inspector);
                });
                output.textures_delta.clear();
                let painted = crate::testing::painted(&output.shapes).into_iter();
                let text = |shape: &egui::Shape| match shape {
                    egui::Shape::Text(text) => {
                        let bounds = text.visual_bounding_rect();
                        Some((text.galley.text().to_owned(), bounds))
                    }
                    _ => None,
                };
                painted.filter_map(text).collect()
            }

            /// The game applies what was sent, then turns the entity by `turn` and is read.
            fn answers(&mut self, turn: Quat) {
                while let Some(ask) = self.remote.queued.pop_front() {
                    match &ask {
                        Ask::Set { sets, gesture, .. } => {
                            if mem::replace(&mut self.gesture, *gesture) != *gesture {
                                self.log.seal();
                            }
                            for Made { id, edit, .. } in sets {
                                let set = crate::ecs::Operation::Set {
                                    entity: *id,
                                    component: edit.component.clone().into(),
                                    path: edit.path.clone(),
                                    value: edit.value.clone(),
                                };
                                self.log.amend(&mut self.world, set).expect("set");
                            }
                        }
                        Ask::Step { step, .. } => {
                            self.log.seal();
                            let stepped = match step {
                                Step::Undo => self.log.undo(&mut self.world),
                                _ => self.log.redo(&mut self.world),
                            };
                            assert!(stepped.expect("stepped"), "{step:?}");
                        }
                        _ => {}
                    }
                    let answer = Ok(r#"{"ticks":0,"entities":[]}"#.to_owned());
                    self.remote.answer(ask, answer, &mut self.inspector);
                }
                let turned = (turn * self.made()).normalize();
                let entity = self.world.entity(self.a).expect("alive");
                let transform = self.world.get_mut::<Transform>(entity);
                transform.expect("a transform").rotation = turned;
                let transform = json!({"translation": [0, 0, 0], "rotation": turned.to_array(),
                    "scale": [1, 1, 1]});
                let matrix = DMat4::IDENTITY.to_cols_array();
                let answer = json!({"name": null, "parent": null, "children": [],
                    "components": {"Transform": transform},
                    "space": {"matrix": matrix, "rotation": [0, 0, 0, 1]}});
                (self.remote).entity(self.a, Ok(answer.to_string()), Some(self.a));
            }

            /// The game's rotation.
            fn made(&self) -> Quat {
                let entity = self.world.entity(self.a).expect("alive");
                let transform = self.world.get::<Transform>(entity);
                transform.expect("a transform").rotation
            }

            /// The rotation the panel draws, and the handles too.
            fn drawn(&self) -> Quat {
                let along = self.remote.along(&[self.a]).expect("placed");
                let drawn = self.remote.current_value(self.a, "Transform", "rotation");
                let Some(Value::Quat(drawn)) = drawn else {
                    panic!("a rotation");
                };
                assert!(along[0].local.rotation.angle_between(drawn) < 1e-3);
                drawn
            }
        }

        /// A drag of an angle in the editor's panel makes the rotation it shows, as one edit,
        /// however long the game takes to answer. An undo or a redo draws ahead what the game's
        /// makes, also where something has turned the entity since or as the drag went on.
        #[test]
        fn a_drag_of_an_angle_steps_ahead_as_the_game_does() {
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let moved = egui::Event::PointerMoved;
            for (start, axis) in [
                ([0.0, 0.0, 0.0], 1),
                // Past a quarter turn of two, a rotation reads as its other angles.
                ([100.0, 0.0, 0.0], 2),
                ([0.0, 0.0, 100.0], 0),
                ([100.0, 0.0, 0.0], 1),
                // Through a quarter turn of Y, and there. X and Z turn about one axis.
                ([20.0, 0.0, 30.0], 1),
                ([0.0, 90.0, 0.0], 0),
                ([0.0, 90.0, 40.0], 2),
            ] {
                // The game answers each frame or every fourth, and may spin the entity.
                for (every, spin) in [(1, 0.0), (4, 0.0), (1, 0.05), (4, 0.05)] {
                    let case = format!("{start:?} about {axis}, {every} frames, spin {spin}");
                    let mut angles = start.map(math::to_radians);
                    let from = math::from_angles(angles);
                    let spin = Quat::from_rotation_z(spin);
                    let mut driven = Driven::new(from);
                    let mut texts = Vec::new();
                    // A grid lays out unseen in its first frame.
                    for _ in 0..3 {
                        texts = driven.frame(Vec::new());
                    }
                    let units = texts.iter().filter(|(text, _)| text == "°");
                    let mut at = units
                        .map(|(_, at)| at.center())
                        .nth(axis)
                        .expect("an angle");
                    driven.frame(vec![moved(at), button(at, true)]);
                    let still = spin == Quat::IDENTITY;
                    for frame in 1..=26 {
                        at.x += 10.0;
                        driven.frame(vec![moved(at)]);
                        angles[axis] += math::to_radians(5.0);
                        let off = driven.drawn().angle_between(math::from_angles(angles));
                        assert!(!still || off < 1e-3, "{case}: {off} off in frame {frame}");
                        if frame % every == 0 {
                            driven.answers(spin);
                        }
                    }
                    driven.frame(vec![button(at, false)]);
                    driven.answers(spin);
                    assert_eq!(driven.log.edits().len(), 1, "{case}: an edit");
                    let off = driven.made().angle_between(math::from_angles(angles));
                    assert!(!still || off < 1e-3, "{case}: {off} off the angles shown");
                    for turn in [0.0, 0.0, 2.0] {
                        for step in [Step::Undo, Step::Redo] {
                            driven.remote.step(step);
                            let drawn = driven.drawn();
                            driven.answers(Quat::IDENTITY);
                            let off = drawn.angle_between(driven.made());
                            assert!(off < 2e-3, "{case}: {step:?} drawn {off} off");
                            driven.answers(Quat::from_rotation_z(turn));
                        }
                    }
                }
            }
        }

        /// Speculative remote Undo and Redo draw ahead immediately, stay applied until the next
        /// `Ask::Entity` refresh (zero flicker), strip immediately on refusal, preserve the shadow
        /// entry on `OPS_OVERWRITES` for "Undo anyway", and clear shadows on `OPS_SCENE_CHANGED`.
        #[test]
        fn remote_undo_and_redo_draw_ahead_keep_until_entity_refresh_and_handle_refusals() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);
            let entity_json = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));

            // 1. Set translation.x from 1.0 -> 9.0.
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(9.0),
                },
                Gesture::Panels,
            );
            let set_ask = remote.queued.pop_front().expect("set ask");
            remote.answer(
                set_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            let updated_json = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[9,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(updated_json.to_owned()), Some(a));
            assert!(remote.waiting.is_empty());

            // 2. Undo queues speculative overlay restoring translation.x = 1.0 BEFORE server reply.
            remote.step(Step::Undo);
            let pending = remote.pending(Some(a));
            assert_eq!(pending.waiting.len(), 1);
            assert_eq!(pending.waiting[0].path, "translation.x");
            assert_eq!(pending.waiting[0].value, Value::F64(1.0));

            // 3. Server refuses with `OPS_OVERWRITES`: overlay strips immediately, BUT shadow
            //    entry is preserved on `shadow_done` so ForceUndo still draws ahead!
            let undo_ask = remote.queued.pop_front().expect("undo ask");
            remote.answer(
                undo_ask,
                Err(Failure::new(gg_world::codes::OPS_OVERWRITES, "overwritten")),
                &mut inspector,
            );
            assert!(
                remote.pending(Some(a)).waiting.is_empty(),
                "stripped on refusal"
            );
            assert_eq!(inspector.forcible, Some(Step::ForceUndo));
            assert_eq!(remote.shadow_done.len(), 1, "preserved for Undo anyway");

            // 4. ForceUndo draws ahead with translation.x = 1.0 again, accepts, keeps overlay
            //    applied until `Ask::Entity(a)` refresh (zero flicker), then clears on refresh.
            remote.step(Step::ForceUndo);
            assert_eq!(remote.pending(Some(a)).waiting[0].value, Value::F64(1.0));
            let force_ask = remote.queued.pop_front().expect("force undo");
            remote.answer(
                force_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            assert_eq!(
                remote.pending(Some(a)).waiting.len(),
                1,
                "kept until entity refresh for zero flicker"
            );
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));
            assert!(
                remote.pending(Some(a)).waiting.is_empty(),
                "cleared after refresh"
            );

            // 5. Redo draws ahead with translation.x = 9.0.
            remote.step(Step::Redo);
            assert_eq!(remote.pending(Some(a)).waiting[0].value, Value::F64(9.0));
            let redo_ask = remote.queued.pop_front().expect("redo");
            // Refused with `OPS_SCENE_CHANGED`: strips overlay AND clears both shadow stacks.
            remote.answer(
                redo_ask,
                Err(Failure::new(
                    gg_world::codes::OPS_SCENE_CHANGED,
                    "scene changed",
                )),
                &mut inspector,
            );
            assert!(remote.pending(Some(a)).waiting.is_empty());
            assert!(remote.shadow_done.is_empty());
            assert!(remote.shadow_undone.is_empty());
        }

        /// Remote `Command::Revert` hides override markers immediately via `Pending.reverts`,
        /// snaps values back to cached prefab baselines, keeps applied until `Ask::Entity`
        /// refresh, and strips cleanly on refusal.
        #[test]
        fn remote_revert_hides_overrides_and_restores_prefab_baseline_ahead() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);
            // Initial read: Transform matches prefab (no overrides) -> baseline cached!
            let base_json = format!(
                r#"{{"name":null,"parent":null,"children":[],"components":{{"Transform":{{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}},"instance":{{"root":"{a}","prefab":"p.prefab","link":"p.prefab","overrides":{{}},"added":[]}}}}"#
            );
            remote.entity(a, Ok(base_json), Some(a));
            // Next read: translation is now overridden to [5, 6, 7].
            let over_json = format!(
                r#"{{"name":null,"parent":null,"children":[],"components":{{"Transform":{{"translation":[5,6,7],"rotation":[0,0,0,1],"scale":[1,1,1]}}}},"instance":{{"root":"{a}","prefab":"p.prefab","link":"p.prefab","overrides":{{"Transform":["translation"]}},"added":[]}}}}"#
            );
            remote.entity(a, Ok(over_json.clone()), Some(a));

            // Queue Revert on Transform.translation -> hides override AND snaps translation back.
            remote.operation(
                Command::Revert(a, "Transform".to_owned(), "translation".to_owned()),
                Some(a),
            );
            let pending = remote.pending(Some(a));
            assert!(pending.reverts_field(a, "Transform", "translation"));
            assert!(!pending.reverts_component(a, "Transform"));
            assert_eq!(pending.waiting.len(), 1);
            assert_eq!(
                pending.waiting[0].value,
                Value::DVec3(DVec3::new(1.0, 2.0, 3.0))
            );

            // On refusal, both revert marker and waiting value strip immediately.
            let rev_ask = remote.queued.pop_front().expect("revert ask");
            remote.answer(
                rev_ask,
                Err(Failure::new("ecs.no_prefab", "unlinked")),
                &mut inspector,
            );
            let pending = remote.pending(Some(a));
            assert!(!pending.reverts_field(a, "Transform", "translation"));
            assert!(pending.waiting.is_empty());

            // On acceptance, both stay until `Ask::Entity(a)` refresh, then clear.
            remote.operation(
                Command::Revert(a, "Transform".to_owned(), String::new()),
                Some(a),
            );
            assert!(remote.pending(Some(a)).reverts_component(a, "Transform"));
            let rev_ask = remote.queued.pop_front().expect("revert whole");
            remote.answer(
                rev_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            assert!(remote.pending(Some(a)).reverts_component(a, "Transform"));
            remote.entity(a, Ok(over_json), Some(a));
            assert!(!remote.pending(Some(a)).reverts_component(a, "Transform"));
            assert!(remote.pending(Some(a)).waiting.is_empty());
        }

        /// A cycle in a hierarchy built from reads at two moments leaves the tree and ancestor
        /// walks finite.
        #[test]
        fn a_cycle_between_reads_ends_the_walks() {
            let mut remote = Remote::new("editor");
            remote.probed(probe_json(4, 0, 1, false));
            remote.roots_answered(0, page(1, &[(1, None, &[2])]));
            remote.children_answered(id(1), 0, page(1, &[(2, Some(1), &[1])]));
            // Entities 3 and 4 form a detached cycle.
            remote.children_answered(id(3), 0, page(1, &[(4, Some(3), &[3])]));
            remote.children_answered(id(4), 0, page(1, &[(3, Some(4), &[4])]));
            let expanded = HashSet::from([id(1), id(2)]);
            let tree = crate::inspector::entities::Tree::new(&remote, &expanded);
            assert_eq!(
                tree.len, 3,
                "the root, its child, and the root again, unopened"
            );
            let mut inspector = Inspector::default();
            inspector.open_ancestors(&remote, id(3));
            assert_eq!(inspector.expanded, HashSet::from([id(4)]));
        }

        /// An applied set waits, while its entity is picked, until a later answer of that entity
        /// shows it. A set of an unpicked entity goes at any answer once applied. An answer that
        /// the picked entity is gone says it's despawned.
        #[test]
        fn sets_wait_until_a_read_of_their_entity_shows_them() {
            let mut remote = Remote::new("editor");
            let (a, b, c) = (id(1), id(2), id(3));
            let set = |number, id, applied| Waiting {
                number,
                id,
                edit: Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(1.0),
                },
                applied,
            };
            remote.waiting = vec![
                set(1, a, true),
                set(2, a, false),
                set(3, b, true),
                set(4, c, true),
                set(5, c, false),
            ];
            let other = Err(Failure::new(gg_world::codes::ECS_NO_ENTITY, "gone"));
            remote.entity(b, other, Some(a));
            let numbers = |remote: &Remote| -> Vec<u64> {
                remote.waiting.iter().map(|set| set.number).collect()
            };
            assert_eq!(numbers(&remote), [1, 2, 5], "applied sets of others go");
            let answer = r#"{"id":"","name":null,"parent":null,"children":[],"components":{}}"#;
            remote.entity(a, Ok(answer.to_owned()), Some(a));
            assert_eq!(numbers(&remote), [2, 5], "shown once read after it");
            assert_eq!(remote.alive(a), Some(true));
            assert_eq!(
                remote.pending(Some(a)).waiting.len(),
                1,
                "the picked entity's alone"
            );
            remote.entity(
                a,
                Err(Failure::new(gg_world::codes::ECS_NO_ENTITY, "gone")),
                Some(a),
            );
            assert_eq!(remote.alive(a), Some(false), "despawned");
        }

        /// The link's pick of an entity the cache lacks (one just made) picks it.
        ///
        /// Its first read opens the rows above it. Later reads leave them be. A read finding it
        /// gone unpicks.
        #[test]
        fn the_links_pick_of_an_entity_the_list_hasnt_yet_picks_it() {
            let mut remote = Remote::new("editor");
            remote.probed(probe_json(1, 0, 1, false));
            remote.roots_answered(0, page(1, &[(1, None, &[])]));
            let mut inspector = Inspector::default();
            let link = inspector.link();
            link.pick(Some(id(2)));
            remote.update(&mut inspector);
            inspector.follow(&remote);
            assert_eq!(inspector.picked, Some(id(2)), "not known yet");
            assert!(inspector.expanded.is_empty(), "its parent not known yet");
            remote.update(&mut inspector);
            let child = format!(
                r#"{{"name":null,"parent":"{}","children":[],"components":{{}}}}"#,
                id(1)
            );
            remote.answer(Ask::Entity(id(2)), Ok(child.clone()), &mut inspector);
            assert_eq!(inspector.expanded, HashSet::from([id(1)]), "by its read");
            inspector.expanded.clear();
            remote.answer(Ask::Entity(id(2)), Ok(child), &mut inspector);
            assert!(inspector.expanded.is_empty(), "closed, and left so");
            let gone = Err(Failure::new(gg_world::codes::ECS_NO_ENTITY, "gone"));
            remote.entity(id(2), gone, Some(id(2)));
            link.pick(Some(id(2)));
            remote.update(&mut inspector);
            inspector.follow(&remote);
            assert_eq!(inspector.picked, None, "found gone");
        }

        /// The link reads the pick's component as the last read gave it, with all waiting sets
        /// (whole fields and nested/axis parts) applied in order. Another pick reads none.
        #[test]
        fn a_picks_component_shows_its_waiting_sets_of_whole_fields() {
            let mut remote = Remote::new("editor");
            remote.types = crate::Context::seeded(0).world().types().clone();
            let (a, b) = (id(1), id(2));
            let transform = r#"{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}"#;
            let entity = r#""name":null,"parent":null,"children":[]"#;
            let answer = format!(r#"{{{entity},"components":{{"Transform":{transform}}}}}"#);
            remote.entity(a, Ok(answer), Some(a));
            let set = |number, path: &str, value| Waiting {
                number,
                id: a,
                edit: Edit {
                    component: "Transform".to_owned(),
                    path: path.to_owned(),
                    value,
                },
                applied: false,
            };
            remote
                .waiting
                .push(set(1, "translation", Value::DVec3(DVec3::splat(7.0))));
            remote.waiting.push(set(2, "scale.x", Value::F32(2.0)));
            let (read, value) = remote.component(Some(a), "Transform").expect("read");
            assert_eq!(read, a);
            let transform = Transform::from_value(&value).expect("a transform");
            assert_eq!(transform.translation, DVec3::splat(7.0), "as it will be");
            assert_eq!(
                transform.scale,
                Vec3::new(2.0, 1.0, 1.0),
                "a part of a field also shows as it will be"
            );
            assert_eq!(
                remote.component(Some(a), "Name"),
                None,
                "a component it lacks"
            );
            assert_eq!(remote.component(Some(b), "Transform"), None, "another pick");
            // A tile map reads back whole, as the editor's Paint tool reads one.
            let cx = crate::Context::seeded(0);
            let map = crate::TileMap {
                tiles: vec!["#.#".to_owned()],
                legend: vec![crate::Tile::new('#', 3).solid(), crate::Tile::new('.', 1)].into(),
                columns: 4,
                ..crate::TileMap::default()
            };
            let mut written = String::new();
            json::write(&mut written, &map.to_value(), cx.world());
            let answer = format!(r#"{{{entity},"components":{{"TileMap":{written}}}}}"#);
            remote.entity(a, Ok(answer), Some(a));
            let (_, value) = remote.component(Some(a), "TileMap").expect("read");
            assert_eq!(crate::TileMap::from_value(&value).expect("a map"), map);
        }

        /// Once the game's types are read, a pass takes the link's set of a list whole, as the
        /// editor's Paint tool sets a tile map's rows. The panel then draws the rows as the set
        /// makes them, over a panel's earlier set of one row.
        #[test]
        fn a_link_set_of_a_list_whole_shows_as_it_will_be() {
            let mut inspector = Inspector::remote("editor");
            let mut remote = inspector.remote.take().expect("remote");
            let cx = crate::Context::seeded(0);
            remote.types = cx.world().types().clone();
            (remote.typed, remote.state) = (true, None);
            remote.probed(probe_json(1, 0, 1, false));
            remote.roots_answered(0, page(1, &[(1, None, &[])]));
            assert_eq!(remote.waiting(), None, "the game's world shows");
            let a = id(1);
            inspector.pick(a);
            remote.update(&mut inspector);
            let map = crate::TileMap {
                tiles: vec!["....".to_owned()],
                ..crate::TileMap::default()
            };
            let mut written = String::new();
            json::write(&mut written, &map.to_value(), cx.world());
            let entity = r#""name":null,"parent":null,"children":[]"#;
            let answer = format!(r#"{{{entity},"components":{{"TileMap":{written}}}}}"#);
            remote.entity(a, Ok(answer), Some(a));
            let typed = Edit {
                component: "TileMap".to_owned(),
                path: "tiles[0]".to_owned(),
                value: Value::String("typed".to_owned()),
            };
            remote.set(a, typed, Gesture::Panels);
            let rows = ["####", "#..#"].map(|row| Value::String(row.to_owned()));
            let link = inspector.link();
            link.set(a, "TileMap", "tiles", Value::List(rows.to_vec()));
            let ctx = crate::egui_context();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 2000.0));
            let mut texts = Vec::new();
            // A grid lays out unseen in its first frame.
            for time in 0..3 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(f64::from(time)),
                    ..egui::RawInput::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    let mut pass = Pass::default();
                    inspector.follow(&remote);
                    let pending = remote.pending(inspector.picked);
                    inspector.inspect(&remote, ui, &mut pass, &pending, Play::Stopped);
                    remote.send(pass, &mut inspector);
                });
                output.textures_delta.clear();
                let painted = crate::testing::painted(&output.shapes).into_iter();
                let text = |shape: &egui::Shape| match shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                };
                texts = painted.filter_map(text).collect();
            }
            let shows = |row: &str| texts.iter().any(|text| text == row);
            assert!(shows("####") && shows("#..#"), "as set: {texts:?}");
            assert!(!shows("typed") && !shows("...."), "{texts:?}");
            assert_eq!(link.pending(), [], "sent");
        }

        /// A read places the picked entity by its transform and space (floats read like values).
        #[test]
        fn a_pick_is_placed_by_a_read_of_it_alone() {
            let mut remote = Remote::new("editor");
            let types = crate::Context::seeded(0).world().types().clone();
            remote.types = types.clone();
            let (a, b) = (id(1), id(2));
            let answer = |space: &str| {
                let transform = r#"{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}"#;
                let components = format!(r#""components":{{"Transform":{transform}}}"#);
                let entity = r#""name":null,"parent":null,"children":[]"#;
                Ok(format!("{{{entity},{components}{space}}}"))
            };
            let matrix = |x: &str| format!("[1,0,0,0,0,1,0,0,0,0,1,0,{x},5,0,1]");
            let space = |x: &str| {
                format!(
                    r#","space":{{"matrix":{},"rotation":[0,0,0,1]}}"#,
                    matrix(x)
                )
            };
            remote.entity(a, answer(&space("4")), Some(a));
            let placed = remote.placed(Some(a)).expect("placed");
            let local = Transform {
                translation: DVec3::new(1.0, 2.0, 3.0),
                ..Transform::IDENTITY
            };
            let parent = GlobalTransform {
                matrix: DAffine3::from_translation(DVec3::new(4.0, 5.0, 0.0)),
                rotation: Quat::IDENTITY,
            };
            let expected = Placement {
                id: a,
                local,
                space: parent,
                bounds: None,
                node: false,
                generation: 0,
            };
            assert_eq!(placed, expected);
            let bounds = r#","bounds":{"center":[1,2,3],"radius":2.5}"#;
            remote.entity(a, answer(&format!("{}{bounds}", space("4"))), Some(a));
            let bounded = remote.placed(Some(a)).expect("placed");
            assert_eq!(bounded.bounds, Some((DVec3::new(1.0, 2.0, 3.0), 2.5)));
            let transform = r#"{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}"#;
            let components = format!(r#""components":{{"Transform":{transform},"ModelNode":0}}"#);
            let node = format!(
                r#"{{"name":null,"parent":null,"children":[],{components}{}}}"#,
                space("4")
            );
            remote.entity(a, Ok(node), Some(a));
            assert!(remote.placed(Some(a)).expect("placed").node, "a node");
            assert_eq!(remote.placed(Some(b)), None, "while another is picked");
            for unplaced in ["", &space(r#""inf""#), r#","space":{"rotation":[0,0,0,1]}"#] {
                remote.entity(a, answer(unplaced), Some(a));
                assert_eq!(remote.placed(Some(a)), None, "{unplaced}");
            }
            remote.reach(None);
            remote.types = types;
            remote.entity(a, answer(&space("4")), Some(a));
            let generation = remote.placed(Some(a)).map(|placed| placed.generation);
            assert_eq!(generation, Some(1), "another reach");
            let mut inspector = Inspector {
                picked: Some(a),
                ..Inspector::default()
            };
            remote.update(&mut inspector);
            remote.entity(a, answer(&space("4")), Some(a));
            remote.update(&mut inspector);
            assert!(remote.placed(Some(a)).is_some(), "while it stays picked");
            inspector.picked = Some(b);
            remote.update(&mut inspector);
            inspector.picked = Some(a);
            assert_eq!(remote.placed(Some(a)), None, "back, until a read of it");
        }

        /// The others picked are placed by reads of their own, as the waiting sets will leave them.
        #[test]
        fn the_others_picked_are_placed_by_reads_of_their_own() {
            let mut remote = Remote::new("editor");
            remote.types = crate::Context::seeded(0).world().types().clone();
            let (a, b, c) = (id(1), id(2), id(3));
            let answer = |parent: Option<EntityId>| {
                let parent = parent.map_or("null".to_owned(), |parent| format!(r#""{parent}""#));
                let transform = r#"{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}"#;
                let space =
                    r#""space":{"matrix":[1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1],"rotation":[0,0,0,1]}"#;
                Ok(format!(
                    r#"{{"name":null,"parent":{parent},"children":[],"components":{{"Transform":{transform}}},{space}}}"#
                ))
            };
            remote.probed(probe_json(3, 0, 1, false));
            remote.roots_answered(0, page(2, &[(1, None, &[]), (2, None, &[3])]));
            remote.children_answered(id(2), 0, page(1, &[(3, Some(2), &[])]));
            let mut inspector = Inspector {
                picked: Some(a),
                others: vec![b, c],
                ..Inspector::default()
            };
            remote.update(&mut inspector);
            let picks = [b, c, a];
            assert_eq!(remote.along(&picks), None, "none read");
            remote.entity(a, answer(None), Some(a));
            remote.entity(b, answer(None), Some(a));
            assert_eq!(remote.along(&picks), None, "c not read");
            remote.entity(c, answer(Some(b)), Some(a));
            let ids = |along: Option<Vec<Placement>>| {
                along.map(|along| along.iter().map(|placed| placed.id).collect::<Vec<_>>())
            };
            assert_eq!(ids(remote.along(&picks)), Some(vec![b, a]), "c goes with b");
            remote.waiting.push(Waiting {
                number: 1,
                id: b,
                edit: Edit {
                    component: "Transform".to_owned(),
                    path: "translation".to_owned(),
                    value: Value::DVec3(DVec3::new(7.0, 8.0, 9.0)),
                },
                applied: true,
            });
            remote.entity(a, answer(None), Some(a));
            let along = remote.along(&picks).expect("placed");
            assert_eq!(
                along[0].local.translation,
                DVec3::new(7.0, 8.0, 9.0),
                "as it will be"
            );
            remote.entity(b, answer(None), Some(a));
            assert!(remote.waiting.is_empty(), "shown by b's read");
            let gone = Err(Failure::new(gg_world::codes::ECS_NO_ENTITY, "gone"));
            remote.entity(b, gone, Some(a));
            assert_eq!(
                ids(remote.along(&picks)),
                Some(vec![a]),
                "b gone, placed no more"
            );
        }

        /// The panels' sets of a field are one gesture, which a set of another field ends, as Tab
        /// leads from a number typed to the next.
        #[test]
        fn the_panels_sets_of_another_field_are_another_edit() {
            let mut remote = Remote::new("editor");
            let mut numbers = Vec::new();
            for (path, x) in [("x", 5.0), ("x", 50.0), ("y", 7.0)] {
                let edit = Edit {
                    component: "Transform".to_owned(),
                    path: format!("translation.{path}"),
                    value: Value::F64(x),
                };
                remote.set(id(1), edit, Gesture::Panels);
                numbers.push(remote.open.as_ref().expect("a gesture").number);
            }
            assert_eq!(numbers[0], numbers[1]);
            assert_ne!(numbers[1], numbers[2]);
            assert_eq!(remote.shadow_done.len(), 2, "an undo each");
        }

        /// A gesture's sets of one field of several entities (a drag of several handles) go in one
        /// apply.
        #[test]
        fn a_gestures_sets_of_one_field_of_several_entities_go_as_one_apply() {
            let mut remote = Remote::new("editor");
            let (a, b) = (id(1), id(2));
            let edit = |path: &str, x| Edit {
                component: "Transform".to_owned(),
                path: path.to_owned(),
                value: Value::F32(x),
            };
            remote.set(a, edit("translation.x", 1.0), Gesture::Link);
            remote.set(b, edit("translation.x", 2.0), Gesture::Link);
            remote.set(a, edit("translation.y", 3.0), Gesture::Link);
            let mut sent = Vec::new();
            while let Some(ask) = remote.queued.pop_front() {
                let ask = remote.with_its_gesture(ask);
                sent.push(remote.request(&ask).expect("a request"));
            }
            let set = |of: EntityId, path: &str, x: f32| {
                json!({"set": {"id": of.to_string(), "component": "Transform", "path": path,
                    "value": x}})
            };
            let gesture = remote.open.as_ref().expect("a gesture").number;
            let apply = |operations| {
                (
                    "apply".to_owned(),
                    json!({"operations": operations, "gesture": gesture}),
                )
            };
            assert_eq!(
                sent,
                [
                    apply(vec![
                        set(a, "translation.x", 1.0),
                        set(b, "translation.x", 2.0)
                    ]),
                    apply(vec![set(a, "translation.y", 3.0)]),
                ]
            );
            for (command, name) in [
                (Command::Delete(vec![a, b]), "delete"),
                (Command::Duplicate(vec![a, b]), "duplicate"),
            ] {
                let operation = Ask::Operation {
                    command,
                    picked: Some(b),
                    guard: None,
                    parent: None,
                    number: 1,
                    play: false,
                };
                let (method, params) = remote.request(&operation).expect("a request");
                let operations = params["operations"].as_array().expect("operations");
                let named = operations.iter().map(|operation| &operation[name]["id"]);
                let ids: Vec<_> = named.map(|id| id.as_str().expect("an ID")).collect();
                assert_eq!(
                    (method.as_str(), ids),
                    ("apply", vec![&*a.to_string(), &*b.to_string()])
                );
            }
        }

        /// A read of the picked entity gives what differs from its prefab.
        #[test]
        fn an_instances_read_and_its_prefabs_edits_go_as_the_api_has_them() {
            let mut remote = Remote::new("editor");
            let a = id(1);
            let instance = format!(
                r#"{{"root":"{a}","prefab":"prefabs/lamp.prefab","link":"prefabs/lamp.prefab",
                "overrides":{{"Sprite":["color"]}},"added":["Bob"]}}"#
            );
            let answer = format!(
                r#"{{"name":null,"parent":null,"children":[],"components":{{}},
                "instance":{instance}}}"#
            );
            remote.entity(a, Ok(answer), Some(a));
            let read = remote.instance(a).expect("an instance's");
            assert_eq!(read.link.as_deref(), Some("prefabs/lamp.prefab"));
            let color = ["color".to_owned()];
            assert_eq!(
                read.overrides.get("Sprite").map(Vec::as_slice),
                Some(&color[..])
            );
            assert_eq!(read.added, ["Bob"]);
            assert!(remote.instance(id(2)).is_none(), "not picked");
            assert!(remote.saves_prefabs());
            let ask = |ask: &Ask| remote.request(ask).expect("a request");
            let save = ask(&Ask::SavePrefab(a));
            assert_eq!(
                save,
                ("save_prefab".to_owned(), json!({"id": a.to_string()}))
            );
            assert!(Ask::SavePrefab(a).edits());
            let operation = |command| Ask::Operation {
                command,
                picked: Some(a),
                guard: None,
                parent: None,
                number: 1,
                play: false,
            };
            let unlink = ask(&operation(Command::Unlink(a)));
            let operations = json!({"operations": [{"unlink": {"id": a.to_string()}}]});
            assert_eq!(unlink, ("apply".to_owned(), operations));
            let revert = Command::Revert(a, "Sprite".to_owned(), "color".to_owned());
            let reverted = json!({"revert": {"id": a.to_string(), "component": "Sprite",
                "path": "color"}});
            let operations = json!({"operations": [reverted]});
            assert_eq!(ask(&operation(revert)), ("apply".to_owned(), operations));
        }

        /// A reparent goes as the API's `reparent` takes it, to a parent or the roots. A rename is
        /// a set of the entity's name, or an add of one if it has none.
        #[test]
        fn reparents_and_renames_go_as_the_api_has_them() {
            let mut remote = Remote::new("editor");
            let (a, b) = (id(1), id(2));
            let ask = |remote: &Remote, command| {
                let operation = Ask::Operation {
                    command,
                    picked: Some(a),
                    guard: None,
                    parent: None,
                    number: 1,
                    play: false,
                };
                remote.request(&operation).expect("a request")
            };
            let apply = |operation| ("apply".to_owned(), json!({ "operations": [operation] }));
            let (a_id, b_id) = (a.to_string(), b.to_string());
            let reparent = json!({"reparent": {"id": a_id, "parent": b_id, "in_place": true}});
            assert_eq!(ask(&remote, Command::Reparent(a, Some(b))), apply(reparent));
            let root = json!({"reparent": {"id": a_id, "parent": null, "in_place": true}});
            assert_eq!(ask(&remote, Command::Reparent(a, None)), apply(root));
            let read = |name: &str| {
                let answer =
                    format!(r#"{{"name":{name},"parent":null,"children":[],"components":{{}}}}"#);
                Ok(answer)
            };
            let rename = || Command::Rename(a, "Lamp".to_owned());
            remote.entity(a, read("null"), Some(a));
            let add = json!({"add": {"id": a_id, "component": "Name", "value": {"0": "Lamp"}}});
            assert_eq!(ask(&remote, rename()), apply(add));
            remote.entity(a, read(r#""Old""#), Some(a));
            let set =
                json!({"set": {"id": a_id, "component": "Name", "path": "0", "value": "Lamp"}});
            assert_eq!(ask(&remote, rename()), apply(set));
        }

        /// A set through the link waits until a read of its entity after the game's answer shows
        /// it, not only until the answer.
        #[test]
        fn the_links_sets_wait_until_a_read_shows_them() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let a = id(1);
            remote.waiting.push(Waiting {
                number: 1,
                id: a,
                edit: Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(1.0),
                },
                applied: false,
            });
            let mut waits = Vec::new();
            for applied in [false, true] {
                remote.waiting[0].applied = applied;
                remote.send(Pass::default(), &mut inspector);
                waits.push(inspector.link().waiting());
            }
            let answer = r#"{"id":"","name":null,"parent":null,"children":[],"components":{}}"#;
            remote.entity(a, Ok(answer.to_owned()), Some(a));
            remote.send(Pass::default(), &mut inspector);
            waits.push(inspector.link().waiting());
            assert_eq!(waits, [true, true, false]);
        }

        /// A forced step asks the game to force it.
        #[test]
        fn a_step_refused_for_another_authors_set_offers_it_forced() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let forced = remote.request(&Ask::Step {
                step: Step::ForceUndo,
                number: 1,
                shadow: None,
            });
            assert_eq!(forced, Some(("undo".to_owned(), json!({"force": true}))));
            let redo = remote.request(&Ask::Step {
                step: Step::Redo,
                number: 2,
                shadow: None,
            });
            assert_eq!(redo, Some(("redo".to_owned(), JsonValue::Null)));
            let cases = [
                (Step::Undo, "ops.overwrites", Some(Step::ForceUndo)),
                (Step::Redo, "ops.overwrites", Some(Step::ForceRedo)),
                (Step::Undo, "ecs.no_entity", None),
            ];
            for (step, code, offered) in cases {
                let refused = Err(Failure::new(code, "refused"));
                remote.answer(
                    Ask::Step {
                        step,
                        number: 1,
                        shadow: None,
                    },
                    refused,
                    &mut inspector,
                );
                assert_eq!(inspector.forcible, offered, "{code}");
                assert_eq!(inspector.not_done.as_deref(), Some("refused"));
            }
        }

        /// While the link says edits change only the copy that plays, the link's sets and the
        /// panels' operations go as `apply`s with `play`, without a gesture.
        #[test]
        fn edits_of_only_the_copy_go_with_play_and_a_paste_as_whole_sets() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let link = inspector.link();
            let (a, b) = (id(1), id(2));
            link.playing(Play::CopyOnly);
            link.set(a, "Transform", "translation.x", Value::F64(1.0));
            let named = Name("Lamp".to_owned()).to_value();
            let paste = Command::Paste(vec![a, b], "Name".to_owned(), named);
            let pass = Pass {
                operations: vec![paste],
                ..Pass::default()
            };
            remote.send(pass, &mut inspector);
            link.set(a, "Transform", "translation.y", Value::F64(2.0));
            remote.send(Pass::default(), &mut inspector);
            link.playing(Play::Kept);
            link.set(a, "Transform", "translation.z", Value::F64(3.0));
            remote.send(Pass::default(), &mut inspector);
            let queued: Vec<Ask> = remote.queued.drain(..).collect();
            let sent: Vec<JsonValue> = (queued.iter())
                .map(|ask| remote.request(ask).expect("a request").1)
                .collect();
            let plays: Vec<bool> = (sent.iter())
                .map(|apply| apply["play"].as_bool().unwrap_or(false))
                .collect();
            assert_eq!(plays, [true, true, true, false], "{sent:?}");
            let gestures: Vec<bool> = (sent.iter())
                .map(|apply| apply.get("gesture").is_some())
                .collect();
            assert_eq!(gestures, [false, false, false, true], "{sent:?}");
            let pasted = json!({"0": "Lamp"});
            let set = |of: EntityId| {
                json!({"set": {"id": of.to_string(), "component": "Name", "path": "",
                    "value": pasted}})
            };
            assert_eq!(sent[1]["operations"], json!([set(a), set(b)]));
        }

        /// The link is idle once the game has answered every edit, operations like sets.
        #[test]
        fn the_link_is_idle_once_the_game_has_answered_every_edit() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let link = inspector.link();
            let (asks, asked) = mpsc::channel();
            let (hear, heard) = mpsc::channel();
            remote.connection = Some(Connection { asks, heard });
            (remote.typed, remote.types_due) = (true, false);
            let answer = |remote: &mut Remote, inspector: &mut Inspector, result: &str| {
                hear.send(Heard::Answer(Ok(result.to_owned())))
                    .expect("heard");
                remote.update(inspector);
                remote.send(Pass::default(), inspector);
            };
            let methods = || {
                asked
                    .try_iter()
                    .map(|(method, _)| method)
                    .collect::<Vec<_>>()
            };
            let a = id(1);
            assert!(link.idle(), "nothing made");
            link.set(a, "Transform", "translation.x", Value::F64(1.0));
            assert!(!link.idle(), "until the pass");
            remote.send(Pass::default(), &mut inspector);
            assert_eq!(methods(), ["apply"]);
            assert!(!link.idle(), "until its answer");
            answer(&mut remote, &mut inspector, r#"{"ticks":0,"entities":[]}"#);
            assert_eq!(methods(), ["entities"]);
            assert!(link.idle(), "answered");
            assert!(link.waiting(), "though no read shows it yet");
            let delete = Pass {
                operations: vec![Command::Delete(vec![a])],
                ..Pass::default()
            };
            remote.send(delete, &mut inspector);
            assert!(!link.idle(), "queued behind the probe");
            answer(
                &mut remote,
                &mut inspector,
                &probe_json(0, 0, 1, false).expect("probe"),
            );
            assert_eq!(methods(), ["apply"]);
            assert!(!link.idle(), "until its answer");
            answer(&mut remote, &mut inspector, r#"{"ticks":0,"entities":[]}"#);
            assert!(link.idle(), "answered");
            remote.connection = None;
            remote.queued.push_back(Ask::Step {
                step: Step::Undo,
                number: 99,
                shadow: None,
            });
            remote.send(Pass::default(), &mut inspector);
            assert!(link.idle(), "never to be sent");
        }

        /// `read_path_value` refuses non-unit and non-finite quaternions cleanly without panicking
        /// inside `Quat::to_euler`.
        #[test]
        fn read_path_value_rejects_non_unit_and_non_finite_quaternions() {
            let valid = Quat::from_euler(EulerRot::ZYX, 0.4, -0.25, 0.15).normalize();
            let valid_val = Value::Struct(vec![("rotation".into(), Value::Quat(valid))]);
            let Some(Value::F32(rx)) = read_path_value(&valid_val, "rotation.x") else {
                panic!("valid x");
            };
            assert!((rx - 0.15).abs() < 1e-5, "{rx}");

            for bad_q in [
                Quat::from_xyzw(0.0, 0.0, 0.0, 0.0),
                Quat::from_xyzw(2.0, 0.0, 0.0, 0.0),
                Quat::NAN,
                Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0),
            ] {
                let bad_val = Value::Struct(vec![("rotation".into(), Value::Quat(bad_q))]);
                for path in ["rotation.x", "rotation.y", "rotation.z"] {
                    assert_eq!(read_path_value(&bad_val, path), None, "{bad_q} {path}");
                }
            }
        }

        /// `alive()` returns `None` for cached nodes from an older `fetch_gen` (so `find_remote`
        /// queries `Ask::FindId`), and `probed` prunes unreferenced old-gen nodes while keeping
        /// visible rows flicker-free.
        #[test]
        fn stale_cached_nodes_return_none_from_alive_and_prune_on_probe() {
            let mut remote = Remote::new("editor");
            remote.protocol = Some(9);
            let (a, b, c) = (id(1), id(2), id(3));

            // Entity cached before the first probe gets `seen_gen = 0` and goes stale on probe 1.
            let pre_json = r#"{"name":"Pre","parent":null,"children":[],"components":{}}"#;
            remote.entity(c, Ok(pre_json.to_owned()), None);
            assert_eq!(remote.alive(c), Some(true));
            remote.probed(probe_json(2, 0, 1, false));
            assert_eq!(remote.alive(c), None, "stale and pruned after first probe");
            assert!(!remote.tree.nodes.contains_key(&c));

            // Fetch roots [a, b] at rev 1 (fetch_gen = 1).
            remote.roots_answered(0, page(2, &[(1, None, &[]), (2, None, &[])]));
            assert_eq!(remote.alive(a), Some(true));
            assert_eq!(remote.alive(b), Some(true));

            // Scroll window to just [a] so `b` is no longer in the visible slice.
            remote.roots_answered(0, page(2, &[(1, None, &[])]));
            assert!(remote.tree.nodes.contains_key(&b));

            // Probe bumps revision -> fetch_gen = 2:
            // - Unreferenced `b` is pruned from `tree.nodes`.
            // - Visible `a` stays cached for zero-flicker display, but `alive(a)` is `None`.
            remote.probed(probe_json(1, 0, 2, false));
            assert!(
                !remote.tree.nodes.contains_key(&b),
                "unreferenced old-gen node pruned"
            );
            assert_eq!(
                remote.roots_page(0..1),
                [a],
                "visible root stays flicker-free"
            );
            assert_eq!(remote.alive(a), None, "stale seen_gen returns None");
            assert_eq!(remote.alive(b), None, "pruned node returns None");

            // `find_remote` by stale ID must query `FindRequest::Id(a)` instead of trusting the
            // stale cache entry and picking a potentially despawned entity.
            let mut inspector = Inspector {
                find: a.to_string(),
                ..Inspector::default()
            };
            let mut pass = Pass::default();
            inspector
                .find_remote(&remote, &mut pass)
                .expect("remote find queued");
            assert!(
                matches!(pass.find, Some(FindRequest::Id(found)) if found == a),
                "stale cached ID must dispatch FindRequest::Id"
            );
            assert_eq!(inspector.picked, None, "must not pick stale entity locally");

            // Refreshing the visible slice at fetch_gen = 2 restores `alive(a) == Some(true)`.
            remote.roots_answered(0, page(1, &[(1, None, &[])]));
            assert_eq!(remote.alive(a), Some(true));
        }

        /// `prefab_baselines` invalidates on probe revision bumps, `Ask::SavePrefab`,
        /// `OPS_SCENE_CHANGED`, relinks, and unlinks, and stays bounded across many entities.
        #[test]
        fn prefab_baselines_invalidate_on_revision_save_scene_change_relink_and_bound_size() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);

            let translation = |entity| (entity, "Transform".to_owned(), "translation".to_owned());
            let base_json = |a: EntityId, prefab: &str, x: f64| {
                format!(
                    r#"{{"name":null,"parent":null,"children":[],"components":{{"Transform":{{"translation":[{x},2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}},"instance":{{"root":"{a}","prefab":"{prefab}","link":"{prefab}","overrides":{{}},"added":[]}}}}"#
                )
            };
            remote.entity(a, Ok(base_json(a, "p.prefab", 1.0)), Some(a));
            assert_eq!(
                remote.prefab_baselines.get(&translation(a)),
                Some(&Value::DVec3(DVec3::new(1.0, 2.0, 3.0)))
            );

            // Probe revision bump invalidates cached baselines; fresh read refreshes them.
            remote.probed(probe_json(1, 0, 2, false));
            assert!(remote.prefab_baselines.is_empty());
            remote.entity(a, Ok(base_json(a, "p.prefab", 10.0)), Some(a));
            assert_eq!(
                remote.prefab_baselines.get(&translation(a)),
                Some(&Value::DVec3(DVec3::new(10.0, 2.0, 3.0)))
            );

            // `Ask::SavePrefab` success invalidates cached baselines.
            remote.answer(
                Ask::SavePrefab(a),
                Ok(r#"{"path":"p.prefab","name":"p","ticks":0}"#.to_owned()),
                &mut inspector,
            );
            assert!(remote.prefab_baselines.is_empty());

            // Relinking entity `a` to another prefab replaces its old baselines cleanly.
            remote.entity(a, Ok(base_json(a, "p.prefab", 10.0)), Some(a));
            assert!(remote.prefab_baselines.contains_key(&translation(a)));
            let relinked_overridden = format!(
                r#"{{"name":null,"parent":null,"children":[],"components":{{"Transform":{{"translation":[50,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}},"instance":{{"root":"{a}","prefab":"q.prefab","link":"q.prefab","overrides":{{"Transform":["translation"]}},"added":[]}}}}"#
            );
            remote.entity(a, Ok(relinked_overridden), Some(a));
            assert!(
                !remote.prefab_baselines.contains_key(&translation(a)),
                "old prefab's baseline cleared on relink"
            );

            // `OPS_SCENE_CHANGED` invalidates cached baselines.
            remote.entity(a, Ok(base_json(a, "q.prefab", 20.0)), Some(a));
            assert!(!remote.prefab_baselines.is_empty());
            remote.answer(
                Ask::Step {
                    step: Step::Undo,
                    number: 1,
                    shadow: None,
                },
                Err(Failure::new(
                    gg_world::codes::OPS_SCENE_CHANGED,
                    "scene changed",
                )),
                &mut inspector,
            );
            assert!(remote.prefab_baselines.is_empty());

            // Unlinking removes that entity's baselines.
            remote.entity(a, Ok(base_json(a, "q.prefab", 20.0)), Some(a));
            assert!(remote.prefab_baselines.contains_key(&translation(a)));
            let unlinked = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[20,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(unlinked.to_owned()), Some(a));
            assert!(remote.prefab_baselines.is_empty());

            // Refresh the first entity so the second is evicted when the cache overflows.
            let cap = PREFAB_BASELINE_ENTITIES_CAP as u64;
            for i in (1..=cap).chain([1, cap + 1]) {
                let ent = id(i);
                remote.entity(ent, Ok(base_json(ent, "p.prefab", 1.0)), Some(ent));
            }
            let cached = |i| remote.prefab_baselines.contains_key(&translation(id(i)));
            assert!(cached(1), "refreshed");
            assert!(!cached(2), "least recently used");
            assert!(cached(cap + 1), "newest");
            assert!(remote.prefab_baseline_order.len() <= PREFAB_BASELINE_ENTITIES_CAP);
            assert!(remote.prefab_baselines.len() <= PREFAB_BASELINES_CAP);
        }

        /// Shadow undo handles both pipelined refusals (edit 2 queued before edit 1 fails) and
        /// refused mid-gesture drag updates (rolling `after` back to the last accepted value).
        #[test]
        fn shadow_undo_handles_pipelined_refusals_and_refused_mid_gesture_updates() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);
            let entity_json = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));

            // 1. Pipelined set refusal: queue edit 1, end gesture, queue edit 2, then edit 1 fails.
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(5.0),
                },
                Gesture::Panels,
            );
            remote.end(Gesture::Panels);
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.y".to_owned(),
                    value: Value::F64(9.0),
                },
                Gesture::Panels,
            );
            assert_eq!(remote.shadow_done.len(), 2);
            let ask1 = remote.queued.pop_front().expect("ask1");
            let ask2 = remote.queued.pop_front().expect("ask2");
            remote.answer(
                ask1,
                Err(Failure::new("reflect.out_of_range", "bad x")),
                &mut inspector,
            );
            assert_eq!(
                remote.shadow_done.len(),
                1,
                "edit 1 removed from under edit 2"
            );
            assert!(
                remote.shadow_done[0].label.contains("translation.y"),
                "edit 2 remains intact: {}",
                remote.shadow_done[0].label
            );
            remote.answer(
                ask2,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );

            // 2. Pipelined non-gesture operation refusal: op 2 queued before op 1 fails.
            remote.operation(Command::Add(a, "Name".to_owned(), Value::Opaque), Some(a));
            remote.operation(Command::Remove(a, "Transform".to_owned()), Some(a));
            assert_eq!(remote.shadow_done.len(), 3);
            let op1 = remote.queued.pop_front().expect("op1");
            let op2 = remote.queued.pop_front().expect("op2");
            remote.answer(
                op1,
                Err(Failure::new("reflect.has_component", "already has Name")),
                &mut inspector,
            );
            assert_eq!(remote.shadow_done.len(), 2, "op 1 removed by rposition");
            assert!(
                remote
                    .shadow_done
                    .back()
                    .expect("op2")
                    .label
                    .contains("remove")
            );
            remote.answer(
                op2,
                Err(Failure::new("reflect.missing_component", "missing")),
                &mut inspector,
            );
            assert_eq!(remote.shadow_done.len(), 1);

            // 3. Mid-gesture drag refusal: set 1 accepted (5.0), set 2 refused (999.0) -> `after`
            //    rolls back to 5.0 so Undo -> Redo draws 5.0, not 999.0.
            remote.shadow_done.clear();
            remote.waiting.clear();
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));
            remote.end(Gesture::Panels);
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(5.0),
                },
                Gesture::Panels,
            );
            let drag1 = remote.queued.pop_front().expect("drag1");
            remote.answer(
                drag1,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            // Queue drag2 (10.0), then coalesce with drag3 (999.0), then refuse drag3!
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(10.0),
                },
                Gesture::Panels,
            );
            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(999.0),
                },
                Gesture::Panels,
            );
            let drag3 = remote.queued.pop_front().expect("drag3");
            assert!(remote.queued.is_empty(), "drag2 was coalesced");
            remote.answer(
                drag3,
                Err(Failure::new("reflect.out_of_range", "out of range")),
                &mut inspector,
            );
            assert_eq!(
                remote.shadow_done.len(),
                1,
                "accepted drag1 keeps entry alive"
            );
            let updated_json = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[5,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(updated_json.to_owned()), Some(a));

            // Undo -> accept -> Redo must speculatively draw 5.0 (last accepted), not 999.0!
            remote.step(Step::Undo);
            assert_eq!(remote.pending(Some(a)).waiting[0].value, Value::F64(1.0));
            let undo_ask = remote.queued.pop_front().expect("undo");
            remote.answer(
                undo_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));
            remote.step(Step::Redo);
            assert_eq!(
                remote.pending(Some(a)).waiting[0].value,
                Value::F64(5.0),
                "speculative redo uses last accepted value, not refused drag value"
            );
        }

        /// `Remote::component` applies nested, axis, Euler, Option, and Variant waiting edits.
        #[test]
        fn remote_component_applies_nested_axis_euler_option_and_variant_waiting_edits() {
            let mut remote = Remote::new("editor");
            let a = id(1);
            let custom_val = Value::Struct(vec![(
                "nested".into(),
                Value::Option(Some(Box::new(Value::Variant(
                    "Moving".into(),
                    vec![("speed".into(), Value::F32(2.0))],
                )))),
            )]);
            let entity = Known {
                id: a,
                guard: None,
                name: None,
                parent: None,
                children: Vec::new(),
                children_more: 0,
                has_children: false,
                components: vec!["Transform".to_owned(), "Custom".to_owned()],
                values: vec![Ok(Transform::IDENTITY.to_value()), Ok(custom_val)],
                space: None,
                bounds: None,
                instance: None,
            };
            remote.picked = Some((a, Some(entity)));
            remote.waiting = vec![
                Waiting {
                    number: 1,
                    id: a,
                    edit: Edit {
                        component: "Transform".to_owned(),
                        path: "translation.x".to_owned(),
                        value: Value::F64(7.5),
                    },
                    applied: false,
                },
                Waiting {
                    number: 2,
                    id: a,
                    edit: Edit {
                        component: "Transform".to_owned(),
                        path: "rotation.z".to_owned(),
                        value: Value::F32(0.5),
                    },
                    applied: false,
                },
                Waiting {
                    number: 3,
                    id: a,
                    edit: Edit {
                        component: "Custom".to_owned(),
                        path: "nested.Moving.speed".to_owned(),
                        value: Value::F32(12.0),
                    },
                    applied: false,
                },
            ];

            let (_, tf_val) = remote.component(Some(a), "Transform").expect("Transform");
            let tf = Transform::from_value(&tf_val).expect("valid Transform");
            assert_eq!(tf.translation.x, 7.5);
            let (rz, ry, rx) = tf.rotation.to_euler(EulerRot::ZYX);
            assert!((rz - 0.5).abs() < 1e-5, "{rz}");
            assert!(ry.abs() < 1e-5 && rx.abs() < 1e-5);

            let (_, custom_after) = remote.component(Some(a), "Custom").expect("Custom");
            assert_eq!(
                read_path_value(&custom_after, "nested.Moving.speed"),
                Some(Value::F32(12.0))
            );
        }

        /// Popping the final shadow edit immediately clears `self.undo` (and final redo clears
        /// `self.redo`) even while the opposite shadow stack is temporarily empty.
        #[test]
        fn sync_shadow_labels_clears_undo_immediately_when_final_shadow_edit_is_popped() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            remote.types = crate::Context::seeded(0).world().types().clone();
            let a = id(1);
            let entity_json = r#"{"name":null,"parent":null,"children":[],"components":{"Transform":{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,1,1]}}}"#;
            remote.entity(a, Ok(entity_json.to_owned()), Some(a));

            remote.set(
                a,
                Edit {
                    component: "Transform".to_owned(),
                    path: "translation.x".to_owned(),
                    value: Value::F64(4.0),
                },
                Gesture::Panels,
            );
            assert!(remote.undo.is_some());
            assert!(remote.redo.is_none());
            let set_ask = remote.queued.pop_front().expect("set");
            remote.answer(
                set_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );

            // Popping the final shadow edit clears `self.undo` immediately even before server
            // reply moves the entry onto `shadow_undone`.
            remote.step(Step::Undo);
            assert!(remote.shadow_done.is_empty());
            assert!(remote.shadow_undone.is_empty());
            assert_eq!(
                remote.undo, None,
                "cleared immediately when final edit popped"
            );
            assert_eq!(remote.redo, None);

            // Server accepts undo -> `redo` lights up while `undo` stays `None`.
            let undo_ask = remote.queued.pop_front().expect("undo");
            remote.answer(
                undo_ask,
                Ok(r#"{"ticks":0,"entities":[]}"#.to_owned()),
                &mut inspector,
            );
            assert_eq!(remote.undo, None);
            assert!(remote.redo.is_some());

            // Popping the final redo entry clears `self.redo` immediately while both stacks empty.
            remote.step(Step::Redo);
            assert_eq!(
                remote.redo, None,
                "cleared immediately when final redo popped"
            );
        }
    }
}
