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
//! 3. The active pick, every 50 ms.
//! 4. The others picked, every 250 ms.
//! 5. The list of entities, 10,000 a page, every 250 ms.
//! 6. The client's edits in words, for the Edit menu, after each edit and each list.
//!
//! A set waits, drawn as it will be, until an `entity` answer after its own. An add or remove
//! waits the same way. The game answers a request as its frame starts. So a request takes a frame
//! of the game's and of the editor's, and a game run `--embedded` paces its frames by that.
//!
//! The panels read the game's whole list of entities every 250 ms. That costs the game's main
//! thread a few steps an entity and keeps the list in memory. Reading only the rows a panel shows
//! would bound both by the panel's height. A game of tens of thousands of entities would want that.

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
    use gg_core::math::{DAffine3, DMat4, DVec3, Vec3};
    use serde::Deserialize;
    use serde_json::{Map, Value as JsonValue, json};
    use tracing::field::display;
    use tracing::{info, warn};

    use super::super::commands::Command;
    use super::super::inspected::{Inspected, Pending};
    use super::super::link::{Linking, Picking, Play};
    use super::super::{Edit, Gesture, Inspector, Pass, Placement, Step, forcing};
    use crate::api::json::{self, Remote as Names};
    use crate::ecs::GlobalTransform;
    use crate::reflect::{Reflect, Type, Types, Value};
    use crate::{EntityId, Name, Transform};

    /// How long the connection waits to connect.
    ///
    /// It waits for each answer as long as it takes. A script stopped in the game holds answers
    /// while debugged, and `gg run` ends a game that hangs, closing the connection.
    const CONNECT: Duration = Duration::from_secs(10);

    /// How often the picked entity and the list are read again.
    pub(super) const ENTITY_EVERY: Duration = Duration::from_millis(50);
    pub(super) const LIST_EVERY: Duration = Duration::from_millis(250);

    /// The most entities a page of the list asks for, which is the most `entities` lists.
    pub(super) const PAGE: usize = 10_000;

    /// The per-entity child ID cap `Ask::List` sends to protocol >= 9 engines; overflow children
    /// are reconstructed from `parent` links once all pages arrive.
    const LIST_CHILDREN: usize = 64;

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
        /// The game's types.
        ///
        /// `components` holds its component types in registration order, each with what an add
        /// gives or why it gives nothing. `typed` is true once they're read.
        types: Types,
        components: Vec<(String, Result<Value, String>)>,
        typed: bool,
        /// The entities of the last list read, and the pages of the one being read.
        list: List,
        reading: Option<Vec<gg_api::Listed>>,
        /// The entity-list revision of `list` (0 before read or from an engine older than it),
        /// and the revision of the first page while reading a multi-page list.
        list_revision: u64,
        reading_revision: Option<u64>,
        /// The picked entity as the last `entity` answer gave it while picked.
        ///
        /// - `wanted`: the panels' pick as of the last pass. Its answer may not have come.
        /// - `linking`: the link's asked-for picks as of this update. The list may not have them
        ///   yet.
        picked: Option<(EntityId, Option<Known>)>,
        wanted: Option<EntityId>,
        linking: Vec<EntityId>,
        /// The other picked entities, as of the last pass, each with where it is.
        others: Vec<Other>,
        /// The copies a duplicate of several made (with descendants), and the active pick as
        /// answered.
        ///
        /// The copies with no parent among them are picked once the list has them all, unless the
        /// pick changes first.
        copied: Option<(Vec<EntityId>, Option<EntityId>)>,
        /// The edits to send, in order, and the request waiting for its answer.
        queued: VecDeque<Ask>,
        sent: Option<Ask>,
        /// Whether the last request sent was an edit.
        ///
        /// If so, a due read of the picked entity goes first.
        edited: bool,
        /// When the picked entity and the list were last asked for. `None` asks at once.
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
        /// A list with another revision (a script's reload) has the types asked for again.
        revision: u64,
        /// Whose gesture goes on, and its number.
        ///
        /// Numbers start from a random draw. So another connection of the client's name (after a
        /// game restart) never continues one.
        open: Option<(Gesture, u64)>,
        gestures: u64,
        /// The sets made, numbered, until an `entity` answer after their own shows them.
        waiting: Vec<Waiting>,
        /// The adds and removes asked for, until an `entity` answer after their own shows them.
        changes: Vec<Changing>,
        made: u64,
        /// The edits in words that the client's `undo` and `redo` would step through next.
        undo: Option<String>,
        redo: Option<String>,
        /// How many times it has been reached, to a game or none ([`Placement::generation`]).
        generation: u64,
        /// The assets' paths by ID, as the link last named them
        /// ([`InspectorLink::name_assets`](super::super::InspectorLink::name_assets)).
        paths: HashMap<String, String>,
        /// Whether edits change only the copy that plays, as the link said at the last pass.
        play: bool,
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
        asked: Option<Instant>,
    }

    /// A set made, by its number, of the field `edit` changes of entity `id`.
    struct Made {
        number: u64,
        id: EntityId,
        edit: Edit,
    }

    /// A request, as what's to be done with its answer.
    enum Ask {
        Types,
        /// A page of the list of entities, from the one at `skip`.
        List {
            skip: usize,
        },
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
        },
        Step(Step),
    }

    impl Ask {
        fn edits(&self) -> bool {
            matches!(
                self,
                Self::Set { .. } | Self::Operation { .. } | Self::Step(_) | Self::SavePrefab(_)
            )
        }
    }

    /// A set made, by its number, and whether the game has applied it.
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

    /// The entities of a list read whole, in query order, and how to find each.
    #[derive(Default)]
    struct List {
        entities: Vec<Known>,
        by_id: HashMap<EntityId, usize>,
        roots: Vec<EntityId>,
        root_at: HashMap<EntityId, usize>,
        /// Whether one has been read since the game was reached.
        read: bool,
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
        name: Option<String>,
        parent: Option<EntityId>,
        children: Vec<EntityId>,
        components: Vec<String>,
        values: Vec<Result<Value, String>>,
        space: Option<GlobalTransform>,
        bounds: Option<gg_api::Sphere>,
        instance: Option<gg_api::Instanced>,
    }

    /// What `entity` answers. A game of an older engine doesn't give `space`, `bounds` or
    /// `instance`.
    #[derive(Deserialize)]
    struct Answered {
        name: Option<String>,
        parent: Option<String>,
        children: Vec<String>,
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
                types: Types::default(),
                components: Vec::new(),
                typed: false,
                list: List::default(),
                reading: None,
                list_revision: 0,
                reading_revision: None,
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
                made: 0,
                undo: None,
                redo: None,
                generation: 0,
                paths: HashMap::new(),
                play: false,
            }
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
        /// several's copies once the list has them.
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
                let listed = copied.iter().all(|id| self.list.by_id.contains_key(id));
                if inspector.picked != *picked {
                    self.copied = None;
                } else if listed {
                    let (copied, _) = self.copied.take().expect("copied");
                    let under = |id: &EntityId| {
                        (self.parent(*id)).is_some_and(|parent| copied.contains(&parent))
                    };
                    let copies: Vec<EntityId> =
                        copied.iter().copied().filter(|id| !under(id)).collect();
                    for &id in &copies {
                        inspector.open_ancestors(&*self, id);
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
                Ask::Types => match answer.and_then(|json| read::<gg_api::Types>(&json)) {
                    Ok(given) => match json::described(&given) {
                        Ok(described) => {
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
                Ask::List { skip } => self.listed(skip, answer),
                Ask::Entity(id) => {
                    let read = |picked: &Option<(EntityId, Option<Known>)>| {
                        (picked.as_ref()).is_some_and(|(of, known)| *of == id && known.is_some())
                    };
                    let first = !read(&self.picked);
                    self.entity(id, answer, inspector.picked);
                    // Opens the rows above the pick. A pick of an entity the list didn't have yet
                    // (the link's pick of one just made) couldn't open them. This happens only at
                    // the pick's first read, so that the rows close later.
                    if first && read(&self.picked) {
                        inspector.open_ancestors(&*self, id);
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
                }
                // All of the sets apply or none, like an apply.
                Ask::Set { sets, .. } => {
                    inspector.not_done = None;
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
                            }
                            Err(failure) => {
                                self.waiting.retain(|set| set.number != number);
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
                                    inspector.refuse(&*self, id, component, path, message);
                                }
                            }
                        }
                    }
                }
                Ask::Operation {
                    command,
                    picked,
                    parent,
                    number,
                    play: _,
                } => match answer.and_then(|json| read::<gg_api::Applied>(&json)) {
                    Ok(applied) => {
                        inspector.not_done = None;
                        if let Command::Add(id, component, _) | Command::Remove(id, component) =
                            &command
                        {
                            inspector.forget(*id, component);
                        }
                        let change = self.changes.iter_mut().find(|c| c.number == number);
                        if let Some(change) = change {
                            change.applied = true;
                        }
                        let made: Vec<EntityId> = (applied.entities.iter())
                            .filter_map(|id| id.parse().ok())
                            .collect();
                        let kept = inspector.picked == picked;
                        let several = matches!(&command, Command::Duplicate(ids) if ids.len() > 1);
                        if kept && several {
                            // Copies of several, among the copies of their descendants. The list
                            // tells them apart.
                            self.copied = Some((made, picked));
                        } else if let Some(&made) = made.first().filter(|_| kept) {
                            // The entity made, picked unless the pick changed since.
                            inspector.pick(made);
                            // Opens rows from the parent it was made under, because the list may
                            // not have the entity yet.
                            if let Some(parent) = parent {
                                inspector.expanded.insert(parent);
                                inspector.open_ancestors(&*self, parent);
                            }
                        }
                    }
                    Err(failure) => {
                        self.changes.retain(|change| change.number != number);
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
                Ask::Step(step) => {
                    let code = answer.as_ref().err().map(|failure| failure.code.as_str());
                    inspector.forcible = code.and_then(|code| forcing(step, code));
                    inspector.not_done = answer.err().map(|failure| failure.message);
                }
                Ask::SavePrefab(id) => {
                    match answer.and_then(|json| read::<gg_api::SavedPrefab>(&json)) {
                        Ok(saved) => {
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

        /// Takes in a page of the list, from the entity at `skip`.
        ///
        /// The list is complete once the page's count is reached.
        fn listed(&mut self, skip: usize, answer: Result<String, Failure>) {
            let page = match answer.and_then(|json| read::<gg_api::EntityList>(&json)) {
                Ok(page) => page,
                Err(failure) => {
                    self.reading = None;
                    self.reading_revision = None;
                    let message = format!("Can't list the game's entities: {failure}");
                    self.trouble(Of::List, &failure.code, message);
                    return;
                }
            };
            self.types_due |= page.types != self.revision;
            if page.unchanged {
                self.reading = None;
                self.reading_revision = None;
                self.troubles[Of::List as usize] = None;
                return;
            }
            if skip == 0 {
                self.reading_revision = Some(page.revision);
            } else if self.reading_revision != Some(page.revision) {
                // Pages spanned a world change: force a fresh read next poll.
                self.reading_revision = Some(0);
            }
            let read = self.reading.get_or_insert_with(Vec::new);
            let more = !page.entities.is_empty() && skip + page.entities.len() < page.total;
            read.extend(page.entities);
            if more {
                return;
            }
            let read = self.reading.take().expect("being read");
            let list_revision = self.reading_revision.take().unwrap_or(0);
            let mut list = List {
                read: true,
                ..List::default()
            };
            // Entities coming and going between pages may move one to the next page: list it once.
            let mut seen = HashSet::new();
            let mut capped = Vec::new();
            for listed in read {
                let Ok(id) = listed.id.parse::<EntityId>() else {
                    continue;
                };
                if !seen.insert(id) {
                    continue;
                }
                let ids = |ids: Vec<String>| ids.iter().filter_map(|id| id.parse().ok()).collect();
                let parent = listed.parent.and_then(|parent| parent.parse().ok());
                if parent.is_none() {
                    list.root_at.insert(id, list.roots.len());
                    list.roots.push(id);
                }
                let index = list.entities.len();
                if listed.children_more > 0 {
                    capped.push(index);
                }
                list.by_id.insert(id, index);
                list.entities.push(Known {
                    id,
                    name: listed.name,
                    parent,
                    children: ids(listed.children),
                    components: listed.components,
                    values: Vec::new(),
                    space: None,
                    bounds: None,
                    instance: None,
                });
            }
            if !capped.is_empty() {
                let mut prefixes: HashMap<usize, HashSet<EntityId>> = capped
                    .iter()
                    .map(|&index| {
                        let existing: HashSet<EntityId> =
                            list.entities[index].children.iter().copied().collect();
                        (index, existing)
                    })
                    .collect();
                let links: Vec<(usize, EntityId)> = list
                    .entities
                    .iter()
                    .filter_map(|entity| {
                        let parent = entity.parent?;
                        let &parent_index = list.by_id.get(&parent)?;
                        prefixes
                            .contains_key(&parent_index)
                            .then_some((parent_index, entity.id))
                    })
                    .collect();
                for (parent_index, child_id) in links {
                    if prefixes
                        .get_mut(&parent_index)
                        .expect("checked above")
                        .insert(child_id)
                    {
                        list.entities[parent_index].children.push(child_id);
                    }
                }
            }
            let described = |name: &String| self.types.find(name).is_some();
            let mut named = list.entities.iter().flat_map(|entity| &entity.components);
            self.types_due |= !named.all(described);
            self.list = list;
            self.list_revision = list_revision;
            self.troubles[Of::List as usize] = None;
            self.edits_due = true;
        }

        /// Takes in entity `id`.
        ///
        /// If `id` is still `picked`, it takes its values, read by the game's types. If `id` is
        /// another still picked, it takes its place. It drops the applied sets and changes of `id`
        /// and of any unpicked entity, because they now show. Another picked entity's applied sets
        /// and changes wait for its own read.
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
            let other = other.filter(|_| picked != Some(id));
            if picked != Some(id) && other.is_none() {
                return;
            }
            let answered = match answer.and_then(|json| read::<Answered>(&json)) {
                Ok(answered) => answered,
                // Despawned.
                Err(failure) if failure.code == gg_world::codes::ECS_NO_ENTITY => {
                    self.troubles[Of::Entity as usize] = None;
                    match other {
                        Some(at) => self.others[at].read = Some(None),
                        None => self.picked = Some((id, None)),
                    }
                    return;
                }
                Err(failure) => {
                    let message = format!("Can't read entity {id}: {failure}");
                    self.trouble(Of::Entity, &failure.code, message);
                    return;
                }
            };
            self.troubles[Of::Entity as usize] = None;
            let order = |name: &String| self.components.iter().position(|(n, _)| n == name);
            let mut components: Vec<(String, JsonValue)> =
                answered.components.into_iter().collect();
            components.sort_by_key(|(name, _)| order(name).unwrap_or(usize::MAX));
            let names = Names(&self.types);
            let values = components.iter().map(|(name, value)| {
                let index = self
                    .types
                    .find(name)
                    .ok_or_else(|| format!("`{name}` is a type the game hasn't described"))?;
                json::read(value, &Type::Named(index), &names).map_err(|error| error.to_string())
            });
            let values = values.collect();
            let ids = |ids: Vec<String>| ids.iter().filter_map(|id| id.parse().ok()).collect();
            let entity = Known {
                id,
                name: answered.name,
                parent: answered.parent.and_then(|parent| parent.parse().ok()),
                children: ids(answered.children),
                components: components.into_iter().map(|(name, _)| name).collect(),
                values,
                space: answered
                    .space
                    .as_ref()
                    .and_then(|space| space_of(space, &names)),
                bounds: answered.bounds,
                instance: answered.instance,
            };
            self.types_due |= entity
                .components
                .iter()
                .any(|name| self.types.find(name).is_none());
            match other {
                Some(at) => self.others[at].read = Some(self.place(&entity)),
                None => self.picked = Some((id, Some(entity))),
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

        /// `picked`'s component `name`, by the last read of it, with the waiting sets of its own
        /// fields applied in order ([`InspectorLink::component`]).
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
            let sets = self.waiting.iter().map(|set| (set.id, &set.edit));
            let sets = sets.filter(|(set, edit)| set == id && edit.component == name);
            for (_, edit) in sets {
                if let Value::Struct(fields) = &mut value
                    && let Some((_, field)) =
                        fields.iter_mut().find(|(field, _)| *field == edit.path)
                {
                    *field = edit.value.clone();
                }
            }
            Some((*id, value))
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
            let mut along = Vec::new();
            for &id in picks {
                let placed = match self.others.iter().find(|other| other.id == id) {
                    Some(other) => other.read?,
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
        /// Each applies whole or by vector component, like a link sets them.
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
                        if let (None, &Value::Quat(rotation)) = (axis, value) {
                            local.rotation = rotation;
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
        /// That is the sets of `picked`'s fields, the adds and removes, and the client's edits Undo
        /// and Redo would step through.
        pub(in super::super) fn pending(&self, picked: Option<EntityId>) -> Pending {
            let waiting = self.waiting.iter().filter(|set| Some(set.id) == picked);
            let changes = self.changes.iter();
            Pending {
                waiting: waiting.map(|set| set.edit.clone()).collect(),
                changes: changes
                    .map(|change| (change.id, change.component.clone(), change.adds))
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
        /// 2. the pass's sets of the picked entity's fields (a gesture's sets of one field join
        ///    as one edit);
        /// 3. its operations, each ending the gesture going on, like the link's creates;
        /// 4. the step the Edit menu or keys chose.
        ///
        /// Then it asks for what's next.
        pub(in super::super) fn send(&mut self, pass: Pass, inspector: &mut Inspector) {
            let Pass {
                sets,
                operations,
                saves,
                cues,
                chosen,
                copied,
            } = pass;
            if copied.is_some() {
                inspector.copied = copied;
            }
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
                    self.set(id, edit, Gesture::Panels);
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
                self.queued.push_back(Ask::Step(step));
                self.open = None;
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

        /// Sets the field `edit` changes of `id`, in `gesture`'s edit.
        ///
        /// It begins that edit if another edit or none goes on. Only the latest set of a field in
        /// the gesture waits to be sent, after those made since its last.
        fn set(&mut self, id: EntityId, edit: Edit, gesture: Gesture) {
            let number = match self.open {
                Some((open, number)) if open == gesture => number,
                _ => {
                    self.gestures = self.gestures.wrapping_add(1);
                    self.open = Some((gesture, self.gestures));
                    self.gestures
                }
            };
            // Sets are queued one at a time, like `ask_next` sends them.
            let same = self.queued.iter().position(|ask| {
                matches!(ask, Ask::Set { sets, gesture, .. }
                    if *gesture == number && sets.iter().any(|set| set.id == id
                        && set.edit.component == edit.component && set.edit.path == edit.path))
            });
            if let Some(Ask::Set { sets, .. }) = same.and_then(|at| self.queued.remove(at)) {
                self.waiting
                    .retain(|set| sets.iter().all(|made| made.number != set.number));
            }
            self.made += 1;
            self.waiting.push(Waiting {
                number: self.made,
                id,
                edit: edit.clone(),
                applied: false,
            });
            let made = Made {
                number: self.made,
                id,
                edit,
            };
            self.queued.push_back(Ask::Set {
                sets: vec![made],
                gesture: number,
                play: self.play,
            });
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
            if self.open.is_some_and(|(open, _)| open == gesture) {
                self.open = None;
            }
        }

        /// Sends `command`, an operation the menus chose while `picked` was picked. It ends the
        /// gesture going on.
        fn operation(&mut self, command: Command, picked: Option<EntityId>) {
            self.open = None;
            self.made += 1;
            let parent = match &command {
                Command::Create { parent, .. } => *parent,
                Command::Duplicate(ids) => ids.first().and_then(|&id| self.parent(id)),
                _ => None,
            };
            if let Command::Add(id, component, _) | Command::Remove(id, component) = &command {
                self.changes.push(Changing {
                    number: self.made,
                    id: *id,
                    component: component.clone(),
                    adds: matches!(command, Command::Add(..)),
                    applied: false,
                });
            }
            self.queued.push_back(Ask::Operation {
                command,
                picked,
                parent,
                number: self.made,
                play: self.play,
            });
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
            let ask = if types {
                self.types_at = Some(Instant::now());
                Ask::Types
            } else if !self.typed {
                // Nothing is read or written except by the types.
                return;
            } else if !self.queued.is_empty() && !(self.edited && entity_due) {
                let ask = self.queued.pop_front().expect("one queued");
                self.with_its_gesture(ask)
            } else if let (Some(id), true) = (picked, entity_due) {
                self.entity_at = Some(Instant::now());
                Ask::Entity(id)
            } else if let Some(other) = (self.others.iter_mut()).find(|o| due(o.asked, LIST_EVERY))
            {
                // The others picked, as often as the list.
                other.asked = Some(Instant::now());
                Ask::Entity(other.id)
            } else if let Some(read) = &self.reading {
                Ask::List { skip: read.len() }
            } else if due(self.list_at, LIST_EVERY) {
                self.list_at = Some(Instant::now());
                Ask::List { skip: 0 }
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
                let apply = gg_api::Apply {
                    operations,
                    gesture,
                    play,
                };
                let params = serde_json::to_value(apply).expect("an apply serializes");
                Some(("apply".to_owned(), params))
            };
            let id = |id: &EntityId| id.to_string();
            match ask {
                Ask::Types => Some(("types".to_owned(), JsonValue::Null)),
                Ask::List { skip } => {
                    let mut params = match (skip, self.list_revision) {
                        (0, revision) if revision != 0 => {
                            json!({"skip": 0, "take": PAGE, "since": revision})
                        }
                        _ => json!({"skip": skip, "take": PAGE}),
                    };
                    if self.protocol.is_some_and(|protocol| protocol >= 9) {
                        params["children"] = json!(LIST_CHILDREN);
                    }
                    Some(("entities".to_owned(), params))
                }
                Ask::Entity(of) => {
                    let mut params = json!({"id": id(of)});
                    if self.protocol.is_some_and(|protocol| protocol >= 9) {
                        params["children"] = json!(0);
                    }
                    Some(("entity".to_owned(), params))
                }
                Ask::Edits => Some(("edits".to_owned(), json!({"author": self.client}))),
                &Ask::Set {
                    ref sets,
                    gesture,
                    play,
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
                        // A set of the name it has, by the list, or an add of one.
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
                Ask::Step(Step::Undo) => Some(("undo".to_owned(), JsonValue::Null)),
                Ask::Step(Step::Redo) => Some(("redo".to_owned(), JsonValue::Null)),
                Ask::Step(Step::ForceUndo) => Some(("undo".to_owned(), json!({"force": true}))),
                Ask::Step(Step::ForceRedo) => Some(("redo".to_owned(), json!({"force": true}))),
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

        /// Entity `id`, as the picked entity's answer or the list gives it.
        fn known(&self, id: EntityId) -> Option<&Known> {
            match &self.picked {
                Some((of, Some(entity))) if *of == id => Some(entity),
                _ => self.list.by_id.get(&id).map(|&at| &self.list.entities[at]),
            }
        }

        fn parent(&self, id: EntityId) -> Option<EntityId> {
            self.known(id)?.parent
        }

        /// The list's entities with component `with`, or all.
        fn listed_with<'a>(&'a self, with: Option<&'a str>) -> impl Iterator<Item = EntityId> + 'a {
            let entities = self.list.entities.iter();
            let with = move |entity: &&Known| {
                with.is_none_or(|with| entity.components.iter().any(|name| name == with))
            };
            entities.filter(with).map(|entity| entity.id)
        }
    }

    impl Inspected for Remote {
        fn types(&self) -> &Types {
            &self.types
        }

        fn component_types(&self) -> Box<dyn Iterator<Item = &str> + '_> {
            Box::new(self.components.iter().map(|(name, _)| name.as_str()))
        }

        /// Whether `id` is alive, by the picked entity's answer or the list.
        ///
        /// - Alive if the picked entity's answer or the list has it.
        /// - Not alive if the answer says it's gone or the list lacks it.
        /// - `None` for the picked entity until its answer comes. Also `None` for one the link
        ///   asks to pick (just made, say), because the list may not have it yet.
        fn alive(&self, id: EntityId) -> Option<bool> {
            match &self.picked {
                Some((of, entity)) if *of == id => Some(entity.is_some()),
                _ if self.list.by_id.contains_key(&id) => Some(true),
                _ if self.wanted == Some(id) || self.linking.contains(&id) || !self.list.read => {
                    None
                }
                _ => Some(false),
            }
        }

        fn name(&self, id: EntityId) -> Option<String> {
            self.known(id)?.name.clone()
        }

        fn parent(&self, id: EntityId) -> Option<EntityId> {
            Remote::parent(self, id)
        }

        fn children(&self, id: EntityId) -> Box<dyn Iterator<Item = EntityId> + '_> {
            // Prefer the entity list over `picked` because protocol >= 9 `entity` asks for
            // `children: 0`, while the list holds the full (reconstructed) hierarchy.
            let entity = self
                .list
                .by_id
                .get(&id)
                .map(|&at| &self.list.entities[at])
                .or_else(|| match &self.picked {
                    Some((of, Some(entity))) if *of == id => Some(entity),
                    _ => None,
                });
            let children = entity.map(|entity| entity.children.iter().copied());
            Box::new(children.into_iter().flatten())
        }

        fn components(&self, id: EntityId) -> Vec<&str> {
            let known = self.known(id).map(|entity| entity.components.iter());
            known.into_iter().flatten().map(String::as_str).collect()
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
            if let Some(with) = with
                && !self.components.iter().any(|(name, _)| name == with)
            {
                return Err(format!("the game has no component type `{with}`"));
            }
            Ok(self.listed_with(with).count())
        }

        fn page(&self, with: Option<&str>, rows: Range<usize>) -> Vec<EntityId> {
            let page = self.listed_with(with).skip(rows.start).take(rows.len());
            page.collect()
        }

        fn roots(&self) -> usize {
            self.list.roots.len()
        }

        fn roots_page(&self, at: Range<usize>) -> Vec<EntityId> {
            let roots = &self.list.roots;
            roots[at.start.min(roots.len())..at.end.min(roots.len())].to_vec()
        }

        fn root_index(&self, id: EntityId) -> Option<usize> {
            self.list.root_at.get(&id).copied()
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
            let reading = !(self.typed && self.list.read);
            let state = self.state.as_deref();
            let trouble = self.troubles.iter().flatten().next().map(String::as_str);
            state.or(trouble).or(reading.then_some(READING))
        }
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
        use gg_core::math::Quat;

        use super::*;

        fn id(n: u64) -> EntityId {
            format!("{n:016x}").parse().expect("an ID")
        }

        /// A page of a list of `total` entities, each with its parent and children by number, as
        /// `entities` answers it.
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

        /// A list read in pages is whole once it has the page's count.
        ///
        /// An entity on two pages (one spawned ahead of it moved it) is listed once.
        #[test]
        fn a_list_read_in_pages_lists_each_entity_once() {
            let mut remote = Remote::new("editor");
            remote.listed(0, page(3, &[(1, None, &[]), (2, None, &[])]));
            assert!(!remote.list.read, "not yet whole");
            remote.listed(2, page(4, &[(2, None, &[]), (3, None, &[])]));
            assert!(remote.list.read);
            assert_eq!(remote.count(None), Ok(3));
            assert_eq!(remote.roots_page(0..3), [id(1), id(2), id(3)]);
        }

        /// A list of another revision of the types has the types asked for again.
        ///
        /// A script's reload changes the revision. A list of the same revision doesn't ask.
        #[test]
        fn a_list_of_another_revision_of_the_types_has_them_asked_for_again() {
            let listed = |types: u64| {
                let page = page(1, &[(1, None, &[])]).expect("a page");
                let mut list: gg_api::EntityList = serde_json::from_str(&page).expect("a list");
                list.types = types;
                Ok(serde_json::to_string(&list).expect("a list serializes"))
            };
            let mut remote = Remote::new("editor");
            (remote.typed, remote.types_due, remote.revision) = (true, false, 7);
            remote.listed(0, listed(7));
            assert!(!remote.types_due);
            remote.listed(0, listed(8));
            assert!(remote.types_due);
        }

        /// After reading a list with a non-zero revision, the next poll sends `since`, keeps its
        /// list untouched on an `unchanged` answer, and falls back to omitting `since` for older
        /// engines or multi-page reads spanning two revisions.
        #[test]
        fn list_polls_send_since_and_keep_unchanged_lists() {
            let mut remote = Remote::new("editor");
            // Older engine (revision 0): `since` is omitted.
            remote.listed(0, page(1, &[(1, None, &[])]));
            assert_eq!(remote.list_revision, 0);
            assert_eq!(
                remote.request(&Ask::List { skip: 0 }),
                Some(("entities".to_owned(), json!({"skip": 0, "take": PAGE})))
            );

            // Engine with revision 5: `since: 5` is sent on the next poll.
            let mut list: gg_api::EntityList =
                serde_json::from_str(&page(1, &[(1, None, &[])]).expect("page")).expect("list");
            list.revision = 5;
            remote.listed(0, Ok(serde_json::to_string(&list).expect("json")));
            assert_eq!(remote.list_revision, 5);
            remote.edits_due = false;
            assert_eq!(
                remote.request(&Ask::List { skip: 0 }),
                Some((
                    "entities".to_owned(),
                    json!({"skip": 0, "take": PAGE, "since": 5})
                ))
            );

            // Unchanged answer keeps the existing list and does not re-queue `edits`.
            let unchanged = gg_api::EntityList {
                total: 1,
                entities: Vec::new(),
                types: 0,
                revision: 5,
                unchanged: true,
            };
            remote.listed(0, Ok(serde_json::to_string(&unchanged).expect("json")));
            assert_eq!(remote.count(None), Ok(1));
            assert_eq!(remote.roots_page(0..1), [id(1)]);
            assert_eq!(remote.list_revision, 5);
            assert!(!remote.edits_due);

            // Multi-page read spanning two revisions resets `list_revision` to 0 so the next poll
            // refreshes cleanly.
            let mut p0: gg_api::EntityList =
                serde_json::from_str(&page(2, &[(1, None, &[])]).expect("page")).expect("list");
            p0.revision = 6;
            let mut p1: gg_api::EntityList =
                serde_json::from_str(&page(2, &[(2, None, &[])]).expect("page")).expect("list");
            p1.revision = 7;
            remote.listed(0, Ok(serde_json::to_string(&p0).expect("json")));
            remote.listed(1, Ok(serde_json::to_string(&p1).expect("json")));
            assert_eq!(remote.list_revision, 0);
            assert_eq!(remote.count(None), Ok(2));
        }

        /// A cycle in a hierarchy built from reads at two moments leaves the tree and ancestor
        /// walks finite.
        ///
        /// In such a cycle, an answer names a parent whose listing names the entity as its parent.
        #[test]
        fn a_cycle_between_reads_ends_the_walks() {
            let mut remote = Remote::new("editor");
            let listing: &[(u64, Option<u64>, &[u64])] = &[
                (1, None, &[2]),
                (2, Some(1), &[1]),
                (3, Some(4), &[]),
                (4, Some(3), &[]),
            ];
            remote.listed(0, page(4, listing));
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

        /// The link's pick of an entity the list lacks (one just made) picks it.
        ///
        /// Its first read opens the rows above it. Later reads leave them be. A read finding it
        /// gone unpicks.
        #[test]
        fn the_links_pick_of_an_entity_the_list_hasnt_yet_picks_it() {
            let mut remote = Remote::new("editor");
            remote.listed(0, page(1, &[(1, None, &[])]));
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

        /// The link reads the pick's component as the last read gave it, with the waiting sets of
        /// its own fields, and not those of a part of a field. Another pick reads none.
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
                Vec3::ONE,
                "a part of a field shows once read"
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
            remote.listed(0, page(1, &[(1, None, &[])]));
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
        ///
        /// - No space, or a non-finite one, places nothing.
        /// - Each reach counts a generation.
        /// - A read from before the pick went elsewhere doesn't place it once back.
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
            // The sphere round what it draws, if the game gives one.
            let bounds = r#","bounds":{"center":[1,2,3],"radius":2.5}"#;
            remote.entity(a, answer(&format!("{}{bounds}", space("4"))), Some(a));
            let bounded = remote.placed(Some(a)).expect("placed");
            assert_eq!(bounded.bounds, Some((DVec3::new(1.0, 2.0, 3.0), 2.5)));
            // A `ModelNode` marks a model's node.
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
        ///
        /// Those under another pick aren't placed, because that pick's drag carries them. Nothing
        /// is placed until a read of each, the active one too, has come. One found gone isn't
        /// placed.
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
            // c under b in the list.
            remote.listed(
                0,
                page(3, &[(1, None, &[]), (2, None, &[3]), (3, Some(2), &[])]),
            );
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
            // A read of another, after it's applied, leaves it waiting for a read of b.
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

        /// A gesture's sets of one field of several entities (a drag of several handles) go in one
        /// apply.
        ///
        /// Another field's sets go in another apply. A delete or duplicate of several is one apply
        /// too.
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
            let gesture = remote.open.expect("a gesture").1;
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
        ///
        /// A save as a prefab, an unlink and a revert go as the API's `save_prefab` and `apply`
        /// take them. Each is an edit, and the entity is read again after it.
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
            // The name goes whole, like a create's components.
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
        ///
        /// A step refused for another author's later set offers the forced step. Another refusal
        /// offers none.
        #[test]
        fn a_step_refused_for_another_authors_set_offers_it_forced() {
            let mut remote = Remote::new("editor");
            let mut inspector = Inspector::default();
            let forced = remote.request(&Ask::Step(Step::ForceUndo));
            assert_eq!(forced, Some(("undo".to_owned(), json!({"force": true}))));
            let redo = remote.request(&Ask::Step(Step::Redo));
            assert_eq!(redo, Some(("redo".to_owned(), JsonValue::Null)));
            let cases = [
                (Step::Undo, "ops.overwrites", Some(Step::ForceUndo)),
                (Step::Redo, "ops.overwrites", Some(Step::ForceRedo)),
                (Step::Undo, "ecs.no_entity", None),
            ];
            for (step, code, offered) in cases {
                let refused = Err(Failure::new(code, "refused"));
                remote.answer(Ask::Step(step), refused, &mut inspector);
                assert_eq!(inspector.forcible, offered, "{code}");
                assert_eq!(inspector.not_done.as_deref(), Some("refused"));
            }
        }

        /// While the link says edits change only the copy that plays, the link's sets and the
        /// panels' operations go as `apply`s with `play`, without a gesture, which the server
        /// refuses with `play`. A switch of how edits go ends the gesture, so no apply mixes the
        /// two. A paste goes as one apply of whole-component sets.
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
        ///
        /// - It isn't idle while a set waits for the pass, an edit waits to be sent, or an edit's
        ///   answer hasn't come.
        /// - It is idle before a read shows the edit.
        /// - Edits that can't be sent, with no connection, keep nothing waiting.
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
            assert!(!link.idle(), "queued behind the list");
            answer(&mut remote, &mut inspector, &page(0, &[]).expect("a page"));
            assert_eq!(methods(), ["apply"]);
            assert!(!link.idle(), "until its answer");
            answer(&mut remote, &mut inspector, r#"{"ticks":0,"entities":[]}"#);
            assert!(link.idle(), "answered");
            remote.connection = None;
            remote.queued.push_back(Ask::Step(Step::Undo));
            remote.send(Pass::default(), &mut inspector);
            assert!(link.idle(), "never to be sent");
        }

        /// On protocol >= 9, `Ask::List` sends `children: 64`, `Ask::Entity` sends `children: 0`,
        /// `Remote::listed` reconstructs overflow children from `parent` links without duplicating
        /// the prefix, and `Remote::children` prefers the list over `picked`.
        #[test]
        fn protocol_9_caps_children_and_reconstructs_overflow_from_parent_links() {
            let mut remote = Remote::new("editor");
            // Older protocol (< 9): omits `children` on both `entities` and `entity`.
            remote.protocol = Some(8);
            assert_eq!(
                remote.request(&Ask::List { skip: 0 }),
                Some(("entities".to_owned(), json!({"skip": 0, "take": PAGE})))
            );
            assert_eq!(
                remote.request(&Ask::Entity(id(1))),
                Some(("entity".to_owned(), json!({"id": id(1).to_string()})))
            );

            // Protocol >= 9: sends `children: 64` for `entities` and `children: 0` for `entity`.
            remote.protocol = Some(9);
            assert_eq!(
                remote.request(&Ask::List { skip: 0 }),
                Some((
                    "entities".to_owned(),
                    json!({"skip": 0, "take": PAGE, "children": LIST_CHILDREN})
                ))
            );
            assert_eq!(
                remote.request(&Ask::Entity(id(1))),
                Some((
                    "entity".to_owned(),
                    json!({"id": id(1).to_string(), "children": 0})
                ))
            );

            // Server sends parent with only 2 of its 5 children and `children_more: 3`.
            let parent = id(1);
            let mut entities = vec![gg_api::Listed {
                id: parent.to_string(),
                name: Some("Root".to_owned()),
                parent: None,
                children: vec![id(4).to_string(), id(2).to_string()],
                children_more: 3,
                components: Vec::new(),
                fields: serde_json::Map::new(),
            }];
            for n in 2..=6 {
                entities.push(gg_api::Listed {
                    id: id(n).to_string(),
                    name: None,
                    parent: Some(parent.to_string()),
                    children: Vec::new(),
                    children_more: 0,
                    components: Vec::new(),
                    fields: serde_json::Map::new(),
                });
            }
            let list = gg_api::EntityList {
                total: entities.len(),
                entities,
                types: 0,
                revision: 3,
                unchanged: false,
            };
            remote.listed(0, Ok(serde_json::to_string(&list).expect("json")));
            assert_eq!(
                remote.request(&Ask::List { skip: 0 }),
                Some((
                    "entities".to_owned(),
                    json!({"skip": 0, "take": PAGE, "since": 3, "children": LIST_CHILDREN})
                ))
            );
            // Server prefix order [4, 2] is preserved and remaining children [3, 5, 6] are appended.
            let got: Vec<EntityId> = remote.children(parent).collect();
            assert_eq!(got, [id(4), id(2), id(3), id(5), id(6)]);

            // Even after `entity` returns `children: []` for the picked entity, `children()` still
            // returns the full list hierarchy.
            let picked_json = format!(
                r#"{{"id":"{parent}","name":"Root","parent":null,"children":[],"children_more":5,"components":{{}}}}"#
            );
            remote.entity(parent, Ok(picked_json), Some(parent));
            let got_after_pick: Vec<EntityId> = remote.children(parent).collect();
            assert_eq!(got_after_pick, [id(4), id(2), id(3), id(5), id(6)]);
        }
    }
}
