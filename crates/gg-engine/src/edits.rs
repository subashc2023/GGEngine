//! Edits the engine applies to the world for authors outside the simulation.
//!
//! The authors are the tool API's clients, scene files a game loaded when saved while it runs, and
//! the game's own Inspector ([`Authored`]). Each author undoes and redoes its own edits through its
//! own [`Log`]. Edits apply between ticks, as a frame starts, before the next tick's commands. A
//! recording keeps them as values, as their authors gave them, and a replay applies them there.
//! Reloads of saved scripts are kept and replayed the same way, and no author undoes them.

use gg_core::{Error, Result};

use crate::ecs::{Log, Operation};
use crate::reflect::{self, Ident, Value};
use crate::{EntityId, World};

pub(crate) mod rows;

/// An edit, as an author asks for it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Edit {
    /// Applies `operations` in order as one edit of `author`'s: all or none.
    Apply {
        author: String,
        operations: Vec<Operation>,
    },
    /// Like [`Log::append`]: applies `operations` as part of `author`'s edit just before.
    ///
    /// The values of `operations` hold entities that edit made.
    Append {
        author: String,
        operations: Vec<Operation>,
    },
    /// Like [`Log::amend_all`]: applies `operations`, sets, as part of `author`'s gesture `gesture`
    /// (a drag, say).
    ///
    /// The operations join the author's last edit if the same gesture made that, whatever fields
    /// and entities it sets. So the gesture undoes whole.
    ///
    /// A set of all a tile map's rows after the gesture's first changes only the tiles in which it
    /// differs from the gesture's last. What the game or another author did to others since, such
    /// as craters, stays.
    Amend {
        author: String,
        gesture: u64,
        operations: Vec<Operation>,
    },
    /// Undoes `author`'s last edit.
    ///
    /// If `force`d, it undoes over other authors' later sets of what it changes
    /// ([`Log::undo_forced`]).
    Undo { author: String, force: bool },
    /// Redoes the last edit `author` undid, `force`d like an undo.
    Redo { author: String, force: bool },
    /// Reloads the script at `path` from the project's root, now `text`, through the
    /// [`Scripts`](crate::Scripts) that loaded it. The context applies it.
    Script { path: String, text: String },
    /// Keeps `text` as the scene file at `path` from the asset root when the file is saved.
    ///
    /// The next [`World::change_scene`](crate::World::change_scene) uses it. The context applies
    /// it.
    Scene { path: String, text: String },
    /// Drops every author's log and what they kept, and renews the world through the context.
    ///
    /// The renewal works as [`World::renew`](gg_world::WorldInternal::renew) says. A lockstep host
    /// renews as
    /// it sends its joiner its world, because no joiner log could undo into that world. Its physics
    /// is made again from the world's components, as the joiner makes its own. A replay renews at
    /// the same place.
    Renew,
}

/// What an edit did.
///
/// For an apply, it is the IDs the apply's creates and duplicates spawned, in order. For an undo
/// or redo, it is the edit it stepped through, if any.
#[derive(Debug, PartialEq)]
pub(crate) enum Done {
    Applied(Vec<EntityId>),
    Stepped(Option<Step>),
}

/// An edit an undo or redo stepped through.
#[derive(Debug, PartialEq)]
pub(crate) struct Step {
    pub(crate) operations: Vec<Operation>,
    /// How what it gave back differs from what was taken out ([`Log::changed`]).
    pub(crate) changed: Vec<String>,
}

impl Step {
    /// The step `log` just made, if it `stepped`, through the edit of `operations`.
    fn made(stepped: bool, operations: Option<Vec<Operation>>, log: &Log) -> Option<Self> {
        Some(Self {
            operations: operations.filter(|_| stepped)?,
            changed: log.changed().to_vec(),
        })
    }
}

/// Each author's log, in the order the authors first edited, for the world with serial `world`.
///
/// Another world (cleared, replaced or restored) starts the logs afresh, because their entries are
/// refused there.
#[derive(Default)]
pub(crate) struct Authors {
    logs: Vec<Author>,
    world: Option<u64>,
}

/// An author's log, and the gesture its last edit is part of, if that edit is an amend.
struct Author {
    name: String,
    log: Log,
    gesture: Option<u64>,
    /// The gesture's last set of all the rows of each tile map it draws on, as given. The world may
    /// hold other tiles, because the game and other authors change them meanwhile.
    ///
    /// The world depends on it, so peers and replays hold the same.
    drawn: Vec<Operation>,
}

impl Author {
    /// Ends its gesture.
    fn seal(&mut self) {
        self.log.seal();
        self.gesture = None;
        self.drawn.clear();
    }

    /// The rows its gesture last gave the map whose rows `operation` sets, if both set them all.
    fn drawn(&self, operation: &Operation) -> Option<&Value> {
        self.drawn.iter().find_map(|set| match set {
            Operation::Set { value, .. } if rows::same_field(set, operation) => Some(value),
            _ => None,
        })
    }

    /// Keeps `sets`, of all or one of a tile map's rows, which its gesture just made.
    ///
    /// A set of one row is typed over the map's row as it is, so the next set of all the rows is
    /// compared with them as they are too.
    fn drew(&mut self, sets: Vec<Operation>) {
        for set in sets {
            self.drawn.retain(|kept| kept.entity() != set.entity());
            if rows::all(&set) {
                self.drawn.push(set);
            }
        }
    }
}

impl Authors {
    /// Applies `edit` to `world` and says what it did.
    ///
    /// Fails like [`Log::apply_all`], [`Log::amend_all`], [`Log::undo`] and [`Log::redo`].
    ///
    /// # Panics
    ///
    /// - For a script's reload, a scene file's text or a renewal. No author makes one, because the
    ///   context applies each itself.
    pub(crate) fn edit(&mut self, world: &mut World, edit: Edit) -> Result<Done> {
        if self.world != Some(world.serial()) {
            // Their entries belong to another world. That world keeps what the logs kept, if it's
            // still about.
            self.logs.clear();
            self.world = Some(world.serial());
        }
        // Any other edit of the author's ends its gesture, refused or not. The log ends the
        // gesture on its own too, except for a refused apply. An edit the API refuses as it reads
        // it never comes here or to a recording, and leaves the gesture going.
        if !matches!(edit, Edit::Amend { .. })
            && let Some(author) = self.logs.iter_mut().find(|a| a.name == edit.author())
        {
            author.seal();
        }
        match edit {
            Edit::Script { .. } => unreachable!("a context reloads scripts itself"),
            Edit::Scene { .. } => unreachable!("a context keeps scenes' texts itself"),
            Edit::Renew => unreachable!("a context renews its world itself"),
            Edit::Amend {
                author,
                gesture,
                mut operations,
            } => {
                let author = self.author(author);
                if author.gesture != Some(gesture) {
                    author.seal();
                    author.gesture = Some(gesture);
                }
                let sets: Vec<Operation> = (operations.iter())
                    .filter(|operation| rows::sets_rows(world, operation))
                    .cloned()
                    .collect();
                for operation in &mut operations {
                    if let Some(from) = author.drawn(operation) {
                        rows::redraw(operation, from, world);
                    }
                }
                author.log.amend_all(world, operations)?;
                author.drew(sets);
                Ok(Done::Applied(Vec::new()))
            }
            // Nothing to log, nor any author to list.
            Edit::Apply { operations, .. } if operations.is_empty() => {
                Ok(Done::Applied(Vec::new()))
            }
            Edit::Apply { author, operations } => {
                let log = &mut self.author(author).log;
                log.apply_all(world, operations)?;
                Ok(Done::Applied(made(log)))
            }
            Edit::Append { author, operations } => {
                let log = &mut self.author(author).log;
                log.append(world, operations)?;
                Ok(Done::Applied(made(log)))
            }
            Edit::Undo { author, .. } | Edit::Redo { author, .. } if !self.has(&author) => {
                Ok(Done::Stepped(None))
            }
            Edit::Undo { author, force } => {
                let log = &mut self.author(author.clone()).log;
                let undoable = log.undoable().map(<[Operation]>::to_vec);
                let undone = if force {
                    log.undo_forced(world)
                } else {
                    log.undo(world)
                };
                let undone = undone.map_err(|error| self.waits(world, error, &author, false))?;
                let log = &self.author(author).log;
                Ok(Done::Stepped(Step::made(undone, undoable, log)))
            }
            Edit::Redo { author, force } => {
                let log = &mut self.author(author.clone()).log;
                let redoable = log.redoable().map(<[Operation]>::to_vec);
                let redone = if force {
                    log.redo_forced(world)
                } else {
                    log.redo(world)
                };
                let redone = redone.map_err(|error| self.waits(world, error, &author, true))?;
                let log = &self.author(author).log;
                Ok(Done::Stepped(Step::made(redone, redoable, log)))
            }
        }
    }

    /// The entities of `world` whose maps `edit` needs made before it applies there
    /// ([`rows::maps_of`]).
    #[cfg(feature = "dev")]
    pub(crate) fn maps_of(&self, world: &World, edit: &Edit) -> Vec<EntityId> {
        let log = |author: &str| {
            let mut logs = self.logs(world);
            logs.find(|(name, _)| *name == author).map(|(_, log)| log)
        };
        let (given, stepped) = match edit {
            Edit::Apply { operations, .. } | Edit::Amend { operations, .. } => {
                (&operations[..], None)
            }
            // A refused append undoes the edit it adds to.
            Edit::Append { author, operations } => {
                (&operations[..], log(author).and_then(Log::undoable))
            }
            Edit::Undo { author, .. } => (&[][..], log(author).and_then(Log::undoable)),
            Edit::Redo { author, .. } => (&[][..], log(author).and_then(Log::redoable)),
            Edit::Script { .. } | Edit::Scene { .. } | Edit::Renew => return Vec::new(),
        };
        let mut maps = rows::maps_of(world, given);
        maps.extend(rows::maps_of(world, stepped.unwrap_or_default()));
        maps
    }

    /// `error`, which refused `author`'s undo, or redo if `undone`.
    ///
    /// Where the step waits for an entity (`ops.entity_out`), it also says whose edit to undo or
    /// redo first. Where no author's brings the entity back, the step's edit is dropped instead,
    /// or it would block its author's earlier edits for good.
    fn waits(&mut self, world: &mut World, error: Error, author: &str, undone: bool) -> Error {
        if error.code() != gg_world::codes::OPS_ENTITY_OUT {
            return error;
        }
        let log = self.logs.iter().find(|by| by.name == author);
        let mut others = self.logs.iter().filter(|by| by.name != author);
        let first = others.find_map(|by| Some((&by.name, by.log.keeps_for(&log?.log, undone)?)));
        let Some((name, (operation, theirs))) = first else {
            let log = &mut self.author(author.to_owned()).log;
            return log.give_up(world, undone, error);
        };
        let step = if theirs { "Redo" } else { "Undo" };
        let message = format!(
            "{error}, so this edit stays in the log until that's back. {step} `{name}`'s \
             {operation} first"
        );
        error.with_message(message)
    }

    /// Ends `author`'s gesture, like any edit of theirs except an amend does.
    #[cfg(feature = "dev")]
    pub(crate) fn seal(&mut self, author: &str) {
        if let Some(author) = self.logs.iter_mut().find(|a| a.name == author) {
            author.seal();
        }
    }

    /// Has `author`'s next edit in its gesture start an entry of its own.
    ///
    /// Unlike [`seal`](Self::seal), it leaves what that edit does to the world, so a stroke still
    /// draws on the rows as it last gave them.
    #[cfg(feature = "dev")]
    pub(crate) fn split(&mut self, author: &str) {
        if let Some(author) = self.logs.iter_mut().find(|a| a.name == author) {
            author.log.seal();
        }
    }

    /// The rows that `author` last gave in `gesture`, going on in `world`, for the tile map whose
    /// rows `operation` sets, if both set them all ([`rows`]).
    #[cfg(feature = "dev")]
    pub(crate) fn drawn(
        &self,
        world: &World,
        author: &str,
        gesture: u64,
        operation: &Operation,
    ) -> Option<&Value> {
        let mut logs = self.logs.iter();
        let author = logs.find(|a| a.name == author && a.gesture == Some(gesture))?;
        (author.drawn(operation)).filter(|_| self.world == Some(world.serial()))
    }

    #[cfg(feature = "dev")]
    /// Each author's log, in first-edit order. There are none for a world that replaced the edited
    /// one.
    pub(crate) fn logs(&self, world: &World) -> impl Iterator<Item = (&str, &Log)> {
        let current = self.world == Some(world.serial());
        let logs = self.logs.iter().filter(move |_| current);
        logs.map(|author| (author.name.as_str(), &author.log))
    }

    /// The instances `author`'s last step unlinked, or if `undone`, its last undo, as
    /// [`Log::unlinked`] gives them.
    #[cfg(feature = "dev")]
    pub(crate) fn unlinked(
        &self,
        world: &World,
        author: &str,
        undone: bool,
    ) -> Vec<(EntityId, crate::Prefab)> {
        let mut logs = self.logs(world);
        let log = logs.find(|(name, _)| *name == author);
        log.map_or_else(Vec::new, |(_, log)| log.unlinked(undone))
    }

    /// The links `author`'s last step changed, or if `undone`, its last undo, as
    /// [`Log::relinked`] gives them.
    #[cfg(feature = "dev")]
    pub(crate) fn relinked(
        &self,
        world: &World,
        author: &str,
        undone: bool,
    ) -> Vec<(EntityId, crate::Prefab)> {
        let mut logs = self.logs(world);
        let log = logs.find(|(name, _)| *name == author);
        log.map_or_else(Vec::new, |(_, log)| log.relinked(undone))
    }

    /// Copies of the logs, for a copy of their world.
    ///
    /// Their world has serial `from`, and the copy has serial `to`. Each copied log steps the copy
    /// like its log steps their world ([`Log::copied`]). So an undo of the copy steps on into
    /// edits made before it. There are none if the logs are another world's.
    #[cfg(feature = "dev")]
    pub(crate) fn copied(&self, from: u64, to: u64) -> Authors {
        if self.world != Some(from) {
            return Authors::default();
        }
        let logs = self.logs.iter().map(|author| {
            let mut log = author.log.copied();
            log.rebind(from, to);
            Author {
                name: author.name.clone(),
                log,
                gesture: None,
                drawn: Vec::new(),
            }
        });
        Authors {
            logs: logs.collect(),
            world: Some(to),
        }
    }

    /// Restarts seal every gesture. A gesture number can be reused by a new tool session.
    #[cfg(feature = "dev")]
    pub(crate) fn restored(world: &World, logs: Vec<(String, Log)>) -> Self {
        let logs = logs.into_iter().map(|(name, log)| Author {
            name,
            log,
            gesture: None,
            drawn: Vec::new(),
        });
        Self {
            logs: logs.collect(),
            world: Some(world.serial()),
        }
    }

    fn has(&self, author: &str) -> bool {
        self.logs.iter().any(|logged| logged.name == author)
    }

    fn author(&mut self, author: String) -> &mut Author {
        let at = match self.logs.iter().position(|logged| logged.name == author) {
            Some(at) => at,
            None => {
                self.logs.push(Author {
                    log: Log::named(&format!("`{author}`")),
                    name: author,
                    gesture: None,
                    drawn: Vec::new(),
                });
                self.logs.len() - 1
            }
        };
        &mut self.logs[at]
    }

    /// How many edits the logs hold, done, undone and replaced ([`Log::replaced`]). None if the
    /// logs are another world's.
    ///
    /// Those replaced count so that a refused append, which gives them back as it drops its edit,
    /// leaves one fewer.
    #[cfg(feature = "dev")]
    pub(crate) fn entries(&self, world: &World) -> usize {
        let logs = self.logs.iter().map(|author| author.log.replaced());
        let current = self.world == Some(world.serial());
        self.steppable(world) + logs.filter(|_| current).sum::<usize>()
    }

    /// How many edits the authors could undo or redo. None if the logs are another world's.
    pub(crate) fn steppable(&self, world: &World) -> usize {
        let current = self.world == Some(world.serial());
        let logs = self.logs.iter().filter(|_| current);
        logs.map(|author| author.log.edits().len() + author.log.undone().len())
            .sum()
    }

    /// Drops every log, and what the logs kept from `world` if they are `world`'s.
    pub(crate) fn clear(&mut self, world: &mut World) {
        if self.world == Some(world.serial()) {
            for author in &mut self.logs {
                author.log.clear(world);
            }
        }
        self.logs.clear();
    }
}

/// The edits the game's own Inspectors made since the run last applied them, and what those did.
///
/// As a frame starts, the run applies them in order, between ticks, like the tool API's edits
/// ([`Stack::author`](crate::layer::Stack::author)). The Inspectors read what each did when they
/// next update.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct Authored {
    /// Each edit, tagged as its Inspector [drew](Self::draw) it.
    pub(crate) edits: Vec<(u64, Edit)>,
    /// Tags of edits in `edits` that target only the running play copy (`Play::CopyOnly`).
    pub(crate) play_only: Vec<u64>,
    /// What each edit did, by tag, as the frame's start or a lockstep tick applied it.
    ///
    /// The next frame's start clears it, because an Inspector updates in between.
    pub(crate) done: Vec<(u64, Result<Done>)>,
    /// The tags of the edits a lockstep session applies at a tick to come, by ticket.
    pub(crate) offered: Vec<(crate::net::Ticket, u64)>,
    drawn: u64,
}

#[cfg(feature = "dev")]
impl Authored {
    /// Returns a number no earlier call gave, for an edit's tag or a gesture's.
    pub(crate) fn draw(&mut self) -> u64 {
        self.drawn += 1;
        self.drawn
    }

    /// Queues `edit` under `tag`, recording whether it is play-only (`play`).
    pub(crate) fn push(&mut self, tag: u64, edit: Edit, play: bool) {
        self.edits.push((tag, edit));
        if play {
            self.play_only.push(tag);
        }
    }

    /// Drains queued edits as `(tag, edit, play_only)` tuples in submission order.
    pub(crate) fn take_edits(&mut self) -> Vec<(u64, Edit, bool)> {
        let play = std::mem::take(&mut self.play_only);
        std::mem::take(&mut self.edits)
            .into_iter()
            .map(|(tag, edit)| {
                let is_play = play.contains(&tag);
                (tag, edit, is_play)
            })
            .collect()
    }
}

/// The IDs `log`'s last edit's creates and duplicates spawned, in order.
fn made(log: &Log) -> Vec<EntityId> {
    let made = log.undoable().unwrap_or_default().iter();
    let made = made.flat_map(|operation| match operation {
        Operation::Create { entity, .. } => entity.iter().copied().collect(),
        Operation::Duplicate { copies, .. } => copies.clone(),
        _ => Vec::new(),
    });
    made.collect()
}

impl Edit {
    /// Its author's name. It is empty for a renewal, because no author makes one.
    pub(crate) fn author(&self) -> &str {
        match self {
            Self::Apply { author, .. }
            | Self::Append { author, .. }
            | Self::Amend { author, .. }
            | Self::Undo { author, .. }
            | Self::Redo { author, .. } => author,
            Self::Script { path, .. } | Self::Scene { path, .. } => path,
            Self::Renew => "",
        }
    }

    /// The edit as a value, which a recording keeps.
    ///
    /// Variants:
    ///
    /// - `Apply` and `Append` (author, operations).
    /// - `Amend` (author, gesture, operations).
    /// - `Undo` and `Redo` (author, and `force: true` if forced).
    /// - `Script` and `Scene` (path, text).
    /// - `Renew`.
    ///
    /// Each operation is a variant named like its [`Operation`]'s, with entity IDs as text.
    pub(crate) fn to_value(&self) -> Value {
        let text = |text: &str| Value::String(text.to_owned());
        let author = |author: &str| ("author".into(), text(author));
        match self {
            Self::Amend {
                author: by,
                gesture,
                operations,
            } => Value::Variant(
                "Amend".into(),
                vec![
                    author(by),
                    ("gesture".into(), Value::UInt(*gesture)),
                    (
                        "operations".into(),
                        Value::List(operations.iter().map(operation_value).collect()),
                    ),
                ],
            ),
            Self::Apply {
                author: by,
                operations,
            }
            | Self::Append {
                author: by,
                operations,
            } => {
                let name = if matches!(self, Self::Apply { .. }) {
                    "Apply"
                } else {
                    "Append"
                };
                let operations = operations.iter().map(operation_value).collect();
                Value::Variant(
                    name.into(),
                    vec![author(by), ("operations".into(), Value::List(operations))],
                )
            }
            Self::Undo { author: by, force } | Self::Redo { author: by, force } => {
                let name = if matches!(self, Self::Undo { .. }) {
                    "Undo"
                } else {
                    "Redo"
                };
                let mut fields = vec![author(by)];
                if *force {
                    fields.push(("force".into(), Value::Bool(true)));
                }
                Value::Variant(name.into(), fields)
            }
            Self::Script { path, text: script } | Self::Scene { path, text: script } => {
                let name = if matches!(self, Self::Script { .. }) {
                    "Script"
                } else {
                    "Scene"
                };
                Value::Variant(
                    name.into(),
                    vec![("path".into(), text(path)), ("text".into(), text(script))],
                )
            }
            Self::Renew => Value::Variant("Renew".into(), Vec::new()),
        }
    }

    /// The edit `value` is, as [`to_value`](Self::to_value) writes it.
    ///
    /// Fails like [`Reflect::from_value`](crate::Reflect::from_value), saying where.
    pub(crate) fn from_value(value: &Value) -> Result<Self> {
        let (name, fields) = reflect::variant(value)?;
        match name {
            "Apply" | "Append" => {
                let [author, operations] = reflect::pick(fields, ["author", "operations"])?;
                let author = text(author, "author")?;
                let operations = operation_list(operations)?;
                Ok(if name == "Apply" {
                    Self::Apply { author, operations }
                } else {
                    Self::Append { author, operations }
                })
            }
            "Amend" => {
                // Recordings of format 5 hold one `operation`.
                let one = fields.iter().any(|(field, _)| field == "operation");
                let (author, gesture, operations) = if one {
                    let [author, gesture, operation] =
                        reflect::pick(fields, ["author", "gesture", "operation"])?;
                    let operation = self::operation(operation)
                        .map_err(|error| reflect::within(error, "operation"))?;
                    (author, gesture, vec![operation])
                } else {
                    let [author, gesture, operations] =
                        reflect::pick(fields, ["author", "gesture", "operations"])?;
                    (author, gesture, operation_list(operations)?)
                };
                let &Value::UInt(gesture) = gesture else {
                    let error = reflect::wrong_kind("UInt", gesture);
                    return Err(reflect::within(error, "gesture"));
                };
                Ok(Self::Amend {
                    author: text(author, "author")?,
                    gesture,
                    operations,
                })
            }
            "Undo" | "Redo" => {
                let forced = fields.iter().any(|(field, _)| field == "force");
                let (author, force) = if forced {
                    let [author, force] = reflect::pick(fields, ["author", "force"])?;
                    let &Value::Bool(force) = force else {
                        let error = reflect::wrong_kind("Bool", force);
                        return Err(reflect::within(error, "force"));
                    };
                    (author, force)
                } else {
                    let [author] = reflect::pick(fields, ["author"])?;
                    (author, false)
                };
                let author = text(author, "author")?;
                Ok(if name == "Undo" {
                    Self::Undo { author, force }
                } else {
                    Self::Redo { author, force }
                })
            }
            "Script" | "Scene" => {
                let [path, script] = reflect::pick(fields, ["path", "text"])?;
                let (path, script) = (text(path, "path")?, text(script, "text")?);
                Ok(if name == "Script" {
                    Self::Script { path, text: script }
                } else {
                    Self::Scene { path, text: script }
                })
            }
            "Renew" => Ok(Self::Renew),
            other => Err(reflect::no_variant(
                other,
                &[
                    "Apply", "Append", "Amend", "Undo", "Redo", "Script", "Scene", "Renew",
                ],
            )),
        }
    }
}

/// The operations in list `value`, as [`Edit::to_value`] writes them.
///
/// Errors are located within `operations`.
fn operation_list(value: &Value) -> Result<Vec<Operation>> {
    let Value::List(operations) = value else {
        let error = reflect::wrong_kind("List", value);
        return Err(reflect::within(error, "operations"));
    };
    let operations = operations.iter().enumerate().map(|(i, value)| {
        operation(value).map_err(|error| reflect::within(error, &format!("[{i}]")))
    });
    operations
        .collect::<Result<_>>()
        .map_err(|error| reflect::within(error, "operations"))
}

pub(crate) fn operation_value(operation: &Operation) -> Value {
    let text = |text: &str| Value::String(text.to_owned());
    let maybe =
        |held: &Option<EntityId>| Value::Option(held.as_ref().map(|held| Box::new(id(held))));
    let entity = |entity: &EntityId| -> (Ident, Value) { ("entity".into(), id(entity)) };
    let (name, fields) = match operation {
        Operation::Create {
            entity: made,
            parent,
            components,
        } => (
            "Create",
            vec![
                ("entity".into(), maybe(made)),
                ("parent".into(), maybe(parent)),
                ("components".into(), Value::Struct(components.clone())),
            ],
        ),
        Operation::Duplicate { entity: of, copies } => (
            "Duplicate",
            vec![
                entity(of),
                (
                    "copies".into(),
                    Value::List(copies.iter().map(id).collect()),
                ),
            ],
        ),
        Operation::Delete { entity: of } => ("Delete", vec![entity(of)]),
        Operation::Add {
            entity: of,
            component,
            value,
        } => (
            "Add",
            vec![
                entity(of),
                ("component".into(), text(component)),
                ("value".into(), value.clone()),
            ],
        ),
        Operation::Remove {
            entity: of,
            component,
        } => (
            "Remove",
            vec![entity(of), ("component".into(), text(component))],
        ),
        Operation::Set {
            entity: of,
            component,
            path,
            value,
        } => (
            "Set",
            vec![
                entity(of),
                ("component".into(), text(component)),
                ("path".into(), text(path)),
                ("value".into(), value.clone()),
            ],
        ),
        Operation::Reparent { entity: of, parent } => (
            "Reparent",
            vec![entity(of), ("parent".into(), maybe(parent))],
        ),
        Operation::ReparentInPlace { entity: of, parent } => (
            "ReparentInPlace",
            vec![entity(of), ("parent".into(), maybe(parent))],
        ),
        Operation::Unlink { entity: of } => ("Unlink", vec![entity(of)]),
        Operation::Link { entity: of, prefab } => (
            "Link",
            vec![entity(of), ("prefab".into(), Value::Prefab(*prefab))],
        ),
        Operation::Revert {
            entity: of,
            component,
            path,
        } => (
            "Revert",
            vec![
                entity(of),
                ("component".into(), text(component)),
                ("path".into(), text(path)),
            ],
        ),
    };
    Value::Variant(name.into(), fields)
}

fn id(id: &EntityId) -> Value {
    Value::String(id.to_string())
}

pub(crate) fn operation(value: &Value) -> Result<Operation> {
    let (name, fields) = reflect::variant(value)?;
    let entity = |value: &Value| parse_id(value, "entity");
    let maybe = |value: &Value, field: &str| match value {
        Value::Option(None) => Ok(None),
        Value::Option(Some(id)) => parse_id(id, field).map(Some),
        other => Err(reflect::within(reflect::wrong_kind("Option", other), field)),
    };
    let component = |value: &Value| text(value, "component").map(Ident::from);
    Ok(match name {
        "Create" => {
            let [made, parent, components] =
                reflect::pick(fields, ["entity", "parent", "components"])?;
            let Value::Struct(components) = components else {
                let error = reflect::wrong_kind("Struct", components);
                return Err(reflect::within(error, "components"));
            };
            Operation::Create {
                entity: maybe(made, "entity")?,
                parent: maybe(parent, "parent")?,
                components: components.clone(),
            }
        }
        "Duplicate" => {
            let [of, copies] = reflect::pick(fields, ["entity", "copies"])?;
            let Value::List(copies) = copies else {
                return Err(reflect::within(
                    reflect::wrong_kind("List", copies),
                    "copies",
                ));
            };
            let copies = copies.iter().map(|copy| parse_id(copy, "copies"));
            Operation::Duplicate {
                entity: entity(of)?,
                copies: copies.collect::<Result<_>>()?,
            }
        }
        "Delete" => {
            let [of] = reflect::pick(fields, ["entity"])?;
            Operation::Delete {
                entity: entity(of)?,
            }
        }
        "Add" => {
            let [of, named, value] = reflect::pick(fields, ["entity", "component", "value"])?;
            Operation::Add {
                entity: entity(of)?,
                component: component(named)?,
                value: value.clone(),
            }
        }
        "Remove" => {
            let [of, named] = reflect::pick(fields, ["entity", "component"])?;
            Operation::Remove {
                entity: entity(of)?,
                component: component(named)?,
            }
        }
        "Set" => {
            let [of, named, path, value] =
                reflect::pick(fields, ["entity", "component", "path", "value"])?;
            Operation::Set {
                entity: entity(of)?,
                component: component(named)?,
                path: text(path, "path")?,
                value: value.clone(),
            }
        }
        "Reparent" | "ReparentInPlace" => {
            let [of, parent] = reflect::pick(fields, ["entity", "parent"])?;
            let (entity, parent) = (entity(of)?, maybe(parent, "parent")?);
            match name {
                "Reparent" => Operation::Reparent { entity, parent },
                _ => Operation::ReparentInPlace { entity, parent },
            }
        }
        "Unlink" => {
            let [of] = reflect::pick(fields, ["entity"])?;
            Operation::Unlink {
                entity: entity(of)?,
            }
        }
        "Link" => {
            let [of, prefab] = reflect::pick(fields, ["entity", "prefab"])?;
            let &Value::Prefab(prefab) = prefab else {
                let error = reflect::wrong_kind("Prefab", prefab);
                return Err(reflect::within(error, "prefab"));
            };
            Operation::Link {
                entity: entity(of)?,
                prefab,
            }
        }
        "Revert" => {
            let [of, named, path] = reflect::pick(fields, ["entity", "component", "path"])?;
            Operation::Revert {
                entity: entity(of)?,
                component: component(named)?,
                path: text(path, "path")?,
            }
        }
        other => {
            let names = [
                "Create",
                "Duplicate",
                "Delete",
                "Add",
                "Remove",
                "Set",
                "Reparent",
                "ReparentInPlace",
                "Unlink",
                "Link",
                "Revert",
            ];
            return Err(reflect::no_variant(other, &names));
        }
    })
}

fn text(value: &Value, field: &str) -> Result<String> {
    match value {
        Value::String(text) => Ok(text.clone()),
        other => Err(reflect::within(reflect::wrong_kind("String", other), field)),
    }
}

fn parse_id(value: &Value, field: &str) -> Result<EntityId> {
    let id: Result<EntityId> = text(value, field)?.parse();
    id.map_err(|error: Error| reflect::within(error, field))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transform;

    fn world() -> (World, EntityId) {
        let mut world = World::seeded(1);
        world.register::<Transform>().expect("registered");
        let entity = world.spawn(Transform::IDENTITY);
        let id = world.id(entity).expect("alive");
        (world, id)
    }

    fn set(id: EntityId, y: f32) -> Operation {
        Operation::Set {
            entity: id,
            component: "Transform".into(),
            path: "translation.y".to_owned(),
            value: Value::F64(f64::from(y)),
        }
    }

    fn amend(gesture: u64, operation: Operation) -> Edit {
        Edit::Amend {
            author: "editor".to_owned(),
            gesture,
            operations: vec![operation],
        }
    }

    /// An author's sets in one gesture undo whole.
    ///
    /// Another gesture, or any other edit of the author's between them (refused or not), starts
    /// another edit. Another author's edits of other fields leave the gesture going. Another
    /// author's edit of a field of the gesture's starts another edit too.
    #[test]
    fn a_gestures_sets_undo_whole() {
        let (mut world, id) = world();
        let mut authors = Authors::default();
        let edit = |authors: &mut Authors, world: &mut World, edit| {
            authors.edit(world, edit).expect("applied");
        };
        let y = |world: &World| {
            let entity = world.entity(id).expect("alive");
            world
                .get::<Transform>(entity)
                .expect("a transform")
                .translation
                .y
        };
        let undo = || Edit::Undo {
            author: "editor".to_owned(),
            force: false,
        };
        for y in [1.0, 2.0, 3.0] {
            edit(&mut authors, &mut world, amend(1, set(id, y)));
        }
        let agent = |operation| Edit::Apply {
            author: "agent".to_owned(),
            operations: vec![operation],
        };
        let scale = Operation::Set {
            entity: id,
            component: "Transform".into(),
            path: "scale.x".to_owned(),
            value: Value::F32(2.0),
        };
        edit(&mut authors, &mut world, agent(scale));
        edit(&mut authors, &mut world, amend(1, set(id, 4.0)));
        edit(&mut authors, &mut world, undo());
        assert_eq!(y(&world), 0.0, "the gesture undone whole");
        edit(&mut authors, &mut world, amend(9, set(id, 1.0)));
        edit(&mut authors, &mut world, agent(set(id, 9.0)));
        edit(&mut authors, &mut world, amend(9, set(id, 2.0)));
        edit(&mut authors, &mut world, undo());
        assert_eq!(y(&world), 9.0, "the agent's set stopped the gesture");
        let agent_undo = Edit::Undo {
            author: "agent".to_owned(),
            force: false,
        };
        edit(&mut authors, &mut world, agent_undo);
        edit(&mut authors, &mut world, undo());
        assert_eq!(y(&world), 0.0, "each undone");
        edit(&mut authors, &mut world, amend(2, set(id, 5.0)));
        edit(&mut authors, &mut world, amend(3, set(id, 6.0)));
        edit(&mut authors, &mut world, undo());
        assert_eq!(y(&world), 5.0, "another gesture, another edit");
        // A gesture going on. On its own, the log's refusal would leave this gesture open.
        edit(&mut authors, &mut world, amend(4, set(id, 7.0)));
        let refused = Edit::Apply {
            author: "editor".to_owned(),
            operations: vec![Operation::Delete {
                entity: "0000000000000001".parse().expect("an ID"),
            }],
        };
        assert!(authors.edit(&mut world, refused).is_err());
        edit(&mut authors, &mut world, amend(4, set(id, 8.0)));
        edit(&mut authors, &mut world, undo());
        assert_eq!(y(&world), 7.0, "a refused edit between ends the gesture");
    }

    /// An amend kept as a value, as a recording keeps it, reads back as itself.
    #[test]
    fn an_amend_reads_back_as_it_was_written() {
        let (_, id) = world();
        let amend = amend(u64::MAX, set(id, 2.5));
        let value = amend.to_value();
        assert_eq!(Edit::from_value(&value).expect("an edit"), amend);
        let Value::Variant(name, mut fields) = value else {
            panic!("a variant");
        };
        fields[1].1 = Value::Int(3);
        let error = Edit::from_value(&Value::Variant(name, fields)).expect_err("refused");
        assert_eq!(error.code(), "reflect.wrong_kind", "{error}");
    }

    /// An amend of several operations reads back as itself.
    ///
    /// A format 5 recording's amend, with one `operation`, reads as an amend of that one operation.
    #[test]
    fn an_amend_of_several_sets_reads_back_and_an_older_one_reads_as_one() {
        let (_, id) = world();
        let other: EntityId = "0000000000000002".parse().expect("an ID");
        let several = Edit::Amend {
            author: "editor".to_owned(),
            gesture: 3,
            operations: vec![set(id, 1.0), set(other, 2.0)],
        };
        assert_eq!(
            Edit::from_value(&several.to_value()).expect("an edit"),
            several
        );
        let Value::Variant(name, mut fields) = amend(3, set(id, 1.0)).to_value() else {
            panic!("a variant");
        };
        let Value::List(mut one) = std::mem::replace(&mut fields[2].1, Value::Bool(false)) else {
            panic!("a list");
        };
        fields[2] = ("operation".into(), one.remove(0));
        let older = Edit::from_value(&Value::Variant(name, fields)).expect("an edit");
        assert_eq!(older, amend(3, set(id, 1.0)));
    }

    /// A link reads back with its prefab, as a recording keeps it.
    ///
    /// A link whose prefab isn't one (a name no loaded prefab has) is refused.
    #[test]
    fn a_link_reads_back_with_its_prefab() {
        let (_, id) = world();
        let prefab = crate::Prefab::new(2);
        let apply = Edit::Apply {
            author: "editor".to_owned(),
            operations: vec![Operation::Link { entity: id, prefab }],
        };
        let value = apply.to_value();
        assert_eq!(Edit::from_value(&value).expect("an edit"), apply);
        let unloaded = operation_value(&Operation::Link { entity: id, prefab });
        let Value::Variant(name, mut fields) = unloaded else {
            panic!("a variant");
        };
        fields[1].1 = Value::Opaque;
        let error = operation(&Value::Variant(name, fields)).expect_err("refused");
        assert_eq!(error.code(), "reflect.wrong_kind", "{error}");
    }

    /// An author's undo over another author's later set is refused, naming them, until forced.
    ///
    /// A forced undo or redo reads back as itself. An unforced one is written as before.
    #[test]
    fn an_undo_over_another_authors_set_is_refused_until_forced() {
        let (mut world, id) = world();
        let mut authors = Authors::default();
        let apply = |author: &str, y| Edit::Apply {
            author: author.to_owned(),
            operations: vec![set(id, y)],
        };
        let undo = |force| Edit::Undo {
            author: "gg".to_owned(),
            force,
        };
        authors.edit(&mut world, apply("gg", 1.0)).expect("applied");
        authors
            .edit(&mut world, apply("editor", 2.0))
            .expect("applied");
        let refused = authors
            .edit(&mut world, undo(false))
            .expect_err("over the editor's");
        let message = refused.to_string();
        assert_eq!(refused.code(), "ops.overwrites", "{message}");
        assert!(message.contains("`editor` has set"), "{message}");
        let done = authors.edit(&mut world, undo(true)).expect("forced");
        let step = Step {
            operations: vec![set(id, 1.0)],
            changed: vec![],
        };
        assert_eq!(done, Done::Stepped(Some(step)));
        for edit in [
            undo(true),
            Edit::Redo {
                author: "gg".to_owned(),
                force: true,
            },
        ] {
            assert_eq!(Edit::from_value(&edit.to_value()).expect("an edit"), edit);
        }
        let Value::Variant(_, fields) = undo(false).to_value() else {
            panic!("a variant");
        };
        assert_eq!(fields, [("author".into(), Value::String("gg".to_owned()))]);
    }

    /// An undo that waits for an entity another author's edit took out says whose edit that is, and
    /// whether to undo or redo it. Once a later edit has replaced that one, no step brings the
    /// entity back, so the undo is dropped and its author's earlier edits undo.
    #[test]
    fn an_undo_that_waits_names_the_edit_to_step_first() {
        let (mut world, id) = world();
        let mut authors = Authors::default();
        let [made, under, earlier, later] =
            [0x777, 0x778, 0x779, 0x77a].map(|id| EntityId::new(id).expect("not zero"));
        let create = |entity, parent| Operation::Create {
            entity: Some(entity),
            parent: Some(parent),
            components: Vec::new(),
        };
        let apply = |author: &str, operation| Edit::Apply {
            author: author.to_owned(),
            operations: vec![operation],
        };
        let step = |author: &str, undo| {
            let (author, force) = (author.to_owned(), false);
            match undo {
                true => Edit::Undo { author, force },
                false => Edit::Redo { author, force },
            }
        };
        let delete = |entity| Operation::Delete { entity };
        for edit in [
            apply("gg", create(earlier, id)),
            apply("editor", create(made, id)),
            apply("gg", create(under, made)),
            apply("gg", delete(under)),
            apply("bob", delete(made)),
        ] {
            authors.edit(&mut world, edit).expect("applied");
        }
        let waits = |authors: &mut Authors, world: &mut World, first: String| {
            let refused = authors.edit(world, step("gg", true));
            let refused = refused.expect_err("it's out");
            assert_eq!(refused.code(), "ops.entity_out");
            assert!(refused.to_string().ends_with(&first), "{refused}");
        };
        let first = format!("Undo `bob`'s delete {made} first");
        waits(&mut authors, &mut world, first);
        for author in ["bob", "editor"] {
            let undone = authors.edit(&mut world, step(author, true));
            undone.expect("undone");
        }
        let first = format!("Redo `editor`'s create {made} first");
        waits(&mut authors, &mut world, first);
        for (author, undo) in [("editor", false), ("gg", true)] {
            let stepped = authors.edit(&mut world, step(author, undo));
            stepped.expect("stepped");
        }
        assert!(world.entity(under).is_some());

        for edit in [
            apply("gg", delete(under)),
            step("editor", true),
            apply("editor", create(later, id)),
        ] {
            authors.edit(&mut world, edit).expect("applied");
        }
        // The delete, then the create that it deleted.
        for _ in 0..2 {
            let refused = authors.edit(&mut world, step("gg", true));
            let refused = refused.expect_err("it's out for good");
            assert_eq!(refused.code(), "ecs.no_entity", "{refused}");
        }
        let undone = authors.edit(&mut world, step("gg", true));
        undone.expect("undone");
        assert!(world.entity(earlier).is_none());
    }

    #[cfg(feature = "dev")]
    #[test]
    fn authored_push_and_take_edits_preserve_play_only_flags() {
        let (_world, id) = world();
        let mut authored = Authored::default();
        let t1 = authored.draw();
        let t2 = authored.draw();
        let t3 = authored.draw();
        authored.push(
            t1,
            Edit::Apply {
                author: "inspector".to_owned(),
                operations: vec![set(id, 1.0)],
            },
            false,
        );
        authored.push(
            t2,
            Edit::Amend {
                author: "inspector".to_owned(),
                gesture: 10,
                operations: vec![set(id, 2.0)],
            },
            true,
        );
        authored.push(
            t3,
            Edit::Undo {
                author: "inspector".to_owned(),
                force: false,
            },
            false,
        );
        assert_eq!(authored.play_only, vec![t2]);
        let drained = authored.take_edits();
        assert_eq!(drained.len(), 3);
        assert_eq!(drained[0].0, t1);
        assert!(!drained[0].2);
        assert_eq!(drained[1].0, t2);
        assert!(drained[1].2);
        assert_eq!(drained[2].0, t3);
        assert!(!drained[2].2);
        assert!(authored.edits.is_empty());
        assert!(authored.play_only.is_empty());
    }
}
