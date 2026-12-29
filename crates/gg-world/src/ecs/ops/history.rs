//! Inverses that another build can check and apply.
//!
//! What an edit took out of the world is saved as a world of its own, like a snapshot's. So it
//! comes back by the rules the world does: matched to types that changed since, its assets found
//! by name. An inverse that can't be kept says why when an undo or redo reaches it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use gg_core::math::Quat;
use gg_core::{Error, base64};
use serde::{Deserialize, Serialize};

use super::angle::Angle;
use super::aside::Stayed;
use super::unlinked::{How, Unlike};
use super::{
    Entity, EntityId, Excluded, Expanding, Held, Inverse, Linked, Operation, Parent, Prefab,
    PrefabRoot, Row, Taken, Template, Undo, World, holds_opaque,
};
use crate::codes;
use crate::ecs::table::{AnyColumn, ComponentId};
use crate::ecs::{Budget, Opaque};
use crate::reflect::Value;
use crate::{Model, ModelRoot};

/// An entity's handle in the saved world. [`Handles`] gives the one it has in the next.
pub(in crate::ecs) type Handle = (u32, NonZeroU32);

pub(in crate::ecs) fn handle(entity: Entity) -> Handle {
    (entity.index, entity.generation)
}

/// An operation read back by [`Restoring::decode`], and why this run can't apply it, if it can't.
pub(in crate::ecs) type Decoded = (Operation, Option<String>);

/// What the inverses of a world are saved with.
pub(in crate::ecs) struct Saving<'a> {
    pub(in crate::ecs) world: &'a World,
    /// The entities its logs keep slots for.
    pub(in crate::ecs) vacated: &'a HashMap<Entity, EntityId>,
    /// An operation's text, and why another run can't read it as it is, if it can't.
    pub(in crate::ecs) encode: &'a dyn Fn(&Operation) -> (String, Option<String>),
    /// What prefabs' files held as their instances were taken out, where they hold something else
    /// now. The inverses name each by its place here.
    pub(in crate::ecs) texts: RefCell<Vec<(Prefab, Arc<str>)>>,
    /// Whether `texts` takes no more. An instance that needs another comes back as it was taken.
    pub(in crate::ecs) full: Cell<bool>,
}

/// The handles that entities have in the world restored, by those they had in the saved one.
pub(in crate::ecs) struct Handles {
    /// The vacated entities'. If the world is `moved`, the living ones' too.
    pub(in crate::ecs) now: HashMap<Entity, Entity>,
    /// Whether the world was made of text, so its entities are in other slots. Otherwise a snapshot
    /// loaded each into its own.
    pub(in crate::ecs) moved: bool,
}

impl Handles {
    pub(in crate::ecs) fn of(&self, (index, generation): Handle) -> Entity {
        let entity = Entity { index, generation };
        let same = if self.moved { Entity::DEAD } else { entity };
        self.now.get(&entity).copied().unwrap_or(same)
    }
}

/// What inverses are restored with, for a world that holds what the saved one did.
pub(in crate::ecs) struct Restoring<'a> {
    pub(in crate::ecs) world: &'a World,
    pub(in crate::ecs) handles: &'a Handles,
    /// How what's opaque comes back, as it did in the world.
    pub(in crate::ecs) opaque: Opaque<'a>,
    /// Reverses [`Saving::encode`]. `None` for text that isn't an operation's.
    pub(in crate::ecs) decode: &'a dyn Fn(&str) -> Option<Decoded>,
    /// [`Saving::texts`]. `None` for a prefab the game doesn't have now.
    pub(in crate::ecs) texts: &'a [Option<(Prefab, Arc<str>)>],
}

/// One of [`Saving::texts`], its prefab as an entity's link to it.
#[derive(Serialize, Deserialize)]
pub(in crate::ecs) struct SavedText {
    link: Action,
    text: String,
}

impl SavedText {
    pub(in crate::ecs) fn new(saving: &Saving<'_>, prefab: Prefab, text: &str) -> Self {
        // Only the prefab counts.
        let entity = EntityId::new(1).expect("past 0");
        let link = saving.operation(&Operation::Link { entity, prefab });
        Self {
            link: link.unwrap_or_else(Action::Lost),
            text: text.to_owned(),
        }
    }

    pub(in crate::ecs) fn restore(self, with: &Restoring<'_>) -> Option<(Prefab, Arc<str>)> {
        match self.link.restore(with, &mut Vec::new())? {
            Undo::Apply(Operation::Link { prefab, .. }) => Some((prefab, self.text.into())),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(in crate::ecs) struct SavedInverse {
    action: Action,
    trues: Vec<(String, u64)>,
    exclusive: Vec<SavedExclusive>,
    /// [`Inverse::changed`] of a restart before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changed: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct SavedExclusive {
    to: bool,
    fields: Vec<(u64, String, String)>,
}

#[derive(Serialize, Deserialize)]
enum Action {
    Apply(String),
    /// [`Apply`](Self::Apply), and each entity its values name that a log keeps the slot of, by
    /// its place among the entities they name. The text gives those as dead.
    Naming(String, Vec<(usize, Handle)>),
    /// A set whose old value is its whole component, or held opaque parts it took out, and that
    /// old component.
    Set {
        set: Box<Action>,
        before: SavedRows,
    },
    /// A set of one of a rotation's angles, whose `set` is of the whole rotation: its [`Angle`].
    Turn {
        set: Box<Action>,
        axis: u8,
        was: f32,
        to: f32,
        left: [f32; 4],
    },
    Put {
        entity: u64,
        row: SavedRows,
    },
    Uncreate(Vec<u64>),
    /// An unlink's undo: `link`, and how the unlink found the instance's entities.
    Link {
        link: Box<Action>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unlike: Vec<(u64, SavedHow)>,
    },
    TakeOut {
        reparent: Box<Action>,
        root: u64,
    },
    Restore {
        taken: SavedTaken,
        created: bool,
    },
    /// `taken`'s rows are the entities the prefab gave, then the last `nodes` of its IDs' models'
    /// nodes, then the root's own row with its `PrefabRoot`.
    Relink {
        entity: u64,
        taken: SavedTaken,
        nodes: usize,
        /// `entity`'s link to [`Undo::Relink`]'s `to`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<Box<Action>>,
        given: Vec<String>,
        own: Vec<String>,
        spawned: Vec<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stayed: Vec<SavedStayed>,
    },
    /// `nodes`' last row, past its IDs, is the root's `ModelRoot`, which gives nodes their draws.
    Model {
        entity: u64,
        inner: Box<Action>,
        nodes: SavedTaken,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        stayed: Vec<SavedStayed>,
    },
    /// What the refusal of an undo or redo says.
    Lost(String),
}

/// A [`Stayed`]'s entity and parent.
type SavedStayed = (u64, Option<u64>);

fn saved_stayed(stayed: &[Stayed]) -> Vec<SavedStayed> {
    let stayed = stayed.iter();
    let stayed = stayed.map(|had| (had.entity.get(), had.parent.map(EntityId::get)));
    stayed.collect()
}

/// `None` for an entity of ID 0.
fn restored_stayed(stayed: Vec<SavedStayed>) -> Option<Vec<Stayed>> {
    let id = EntityId::new;
    let stayed = stayed.into_iter().map(|(entity, parent)| {
        let entity = id(entity)?;
        let parent = match parent {
            Some(parent) => Some(id(parent)?),
            None => None,
        };
        Some(Stayed { entity, parent })
    });
    stayed.collect()
}

/// A [`How`], its component by name and its prefab as a link of the entity to it.
#[derive(Serialize, Deserialize)]
enum SavedHow {
    Gone,
    Under(Option<u64>),
    Lacks(String),
    Links(Box<Action>),
}

/// Entities an edit took out, in its order.
#[derive(Serialize, Deserialize)]
struct SavedTaken {
    ids: Vec<u64>,
    rows: SavedRows,
    /// The instances among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    instances: Vec<u64>,
    /// The texts ([`Saving::texts`]) that made each of `instances`, by its place there, whose
    /// prefab gives something else now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    texts: Vec<(usize, Vec<usize>)>,
    /// What its undo can't do for them in another run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changed: Vec<String>,
}

/// What [`SavedTaken::restore`] gives: the entities, their instances, and the row after theirs, if
/// there's one.
struct Given {
    taken: Vec<Taken>,
    instances: Vec<(EntityId, Arc<Template>)>,
    root: Option<Row>,
}

/// What an undo says of an instance that comes back without what its prefab's file changed.
fn as_taken(id: EntityId) -> String {
    format!("entity {id} is as it was taken, without its prefab file's changes since")
}

/// Rows out of the world, saved as [`World::save_packed`] saves a world of only them.
///
/// Row `i`'s entity is in that world's slot `i`. An entity a row names is in the slot of its place
/// in `entities`, without components if it isn't a row's.
#[derive(Serialize, Deserialize)]
pub(in crate::ecs) struct SavedRows {
    /// The rows' entities, then the others that rows name.
    entities: Vec<Handle>,
    rows: usize,
    /// The parent of each row whose parent isn't a row's entity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    parents: Vec<(usize, Handle)>,
    /// The world, in base64.
    world: String,
}

/// A row to save, with its entity ([`Entity::DEAD`] for one that no other row may name) and its
/// entity's parent.
struct Out<'a> {
    entity: Entity,
    parent: Option<Entity>,
    row: Vec<(ComponentId, &'a dyn AnyColumn)>,
}

fn out(row: &Row) -> impl Iterator<Item = (ComponentId, &dyn AnyColumn)> {
    row.iter().map(|(id, column)| (*id, &**column))
}

impl Inverse {
    /// The prefabs of the instances it links again or puts back.
    pub(in crate::ecs) fn linked_prefabs(&self, world: &World) -> impl Iterator<Item = Prefab> {
        let mut undo = &self.undo;
        while let Undo::Exclusive { undo: inner, .. } | Undo::Model { inner, .. } = undo {
            undo = inner;
        }
        let link = match undo {
            Undo::Relink { put, .. } => put.link.as_deref(),
            Undo::Link { column, .. } => Some(&**column),
            _ => None,
        };
        let link = link.map(|column| column.vec::<PrefabRoot>()[0].0);
        let taken = self.undo.taken();
        link.into_iter()
            .chain(taken.filter_map(|taken| prefab_of(world, out(&taken.row))))
    }

    /// It for another run, or why that run can't undo with it.
    ///
    /// A snapshot ends every gesture and append, so the whole column kept for a set's exact
    /// rollback can go.
    pub(in crate::ecs) fn saved(&self, saving: &Saving<'_>) -> SavedInverse {
        let world = saving.world;
        let mut exclusive = Vec::new();
        let mut undo = &self.undo;
        while let Undo::Exclusive {
            undo: inner,
            excluded,
            to,
        } = undo
        {
            let fields = excluded.iter().map(|field| {
                (
                    field.entity.get(),
                    field.component.to_string(),
                    field.field.to_owned(),
                )
            });
            exclusive.push(SavedExclusive {
                to: *to,
                fields: fields.collect(),
            });
            undo = inner;
        }
        let action = if self.of(world) {
            undo.saved(saving).unwrap_or_else(Action::Lost)
        } else {
            Action::Lost("it was made in another world".to_owned())
        };
        let trues = self.trues.iter().filter_map(|&(component, entity)| {
            let name = world.components.name_of(component)?;
            Some((name.to_owned(), entity.get()))
        });
        SavedInverse {
            action,
            trues: trues.collect(),
            exclusive,
            changed: self.changed.clone(),
        }
    }

    /// The entities it keeps slots for.
    pub(in crate::ecs) fn vacated(&self) -> Vec<(Entity, EntityId)> {
        fn each<'a>(undo: &'a Undo, taken: &mut Vec<&'a Taken>) {
            match undo {
                Undo::Restore { taken: these, .. } => taken.extend(these),
                Undo::Relink { put, .. } => taken.extend(put.taken.iter().chain(&put.nodes)),
                Undo::Model { inner, nodes, .. } => {
                    each(inner, taken);
                    taken.extend(nodes);
                }
                Undo::Exclusive { undo, .. } => each(undo, taken),
                Undo::Apply(_)
                | Undo::TakeOut { .. }
                | Undo::Set { .. }
                | Undo::Put { .. }
                | Undo::Uncreate(_)
                | Undo::Link { .. }
                | Undo::Lost(_) => {}
            }
        }
        let mut taken = Vec::new();
        each(&self.undo, &mut taken);
        taken.iter().map(|taken| (taken.entity, taken.id)).collect()
    }

    /// Whether a restart couldn't keep it, so that it's refused.
    pub(in crate::ecs) fn lost(&self) -> bool {
        let mut undo = &self.undo;
        while let Undo::Exclusive { undo: inner, .. } | Undo::Model { inner, .. } = undo {
            undo = inner;
        }
        matches!(undo, Undo::Lost(_))
    }
}

impl Undo {
    /// It for another run. Fails with why that run can't have it.
    fn saved(&self, saving: &Saving<'_>) -> Result<Action, String> {
        let world = saving.world;
        let one = |entity: EntityId, component: ComponentId, column: &dyn AnyColumn| {
            let row = Out {
                entity: world.entity(entity).unwrap_or(Entity::DEAD),
                parent: None,
                row: vec![(component, column)],
            };
            SavedRows::new(world, &[row])
        };
        Ok(match self {
            Self::Apply(operation) => saving.operation(operation)?,
            Self::Set {
                set,
                angle: Some(angle),
                ..
            } => Action::Turn {
                set: Box::new(saving.operation(set)?),
                axis: angle.axis,
                was: angle.was,
                to: angle.to,
                left: angle.left.to_array(),
            },
            Self::Set { set, before, .. } => {
                let op = saving.operation(set)?;
                let Operation::Set {
                    entity,
                    component,
                    path,
                    value,
                } = set
                else {
                    unreachable!("a set's inverse is a set")
                };
                // A restart may have lost the type.
                let before = match (before, world.components.named(component)) {
                    (Some(before), Some(id)) => Some(one(*entity, id, &**before)?),
                    (None, Some(id)) if path.is_empty() => (world.build(id, component, value).ok())
                        .and_then(|whole| one(*entity, id, &*whole).ok()),
                    _ => None,
                };
                match before {
                    Some(before) => Action::Set {
                        set: Box::new(op),
                        before,
                    },
                    None => op,
                }
            }
            Self::Put {
                entity,
                component,
                column,
            } => Action::Put {
                entity: entity.get(),
                row: one(*entity, *component, &**column)?,
            },
            Self::Uncreate(ids) => Action::Uncreate(ids.iter().map(|id| id.get()).collect()),
            Self::Restore {
                taken,
                created,
                instances,
            } => Action::Restore {
                taken: SavedTaken::new(saving, taken, instances, None)?,
                created: *created,
            },
            Self::Relink {
                entity,
                put:
                    Linked {
                        link,
                        row,
                        taken,
                        nodes,
                        held,
                        instances,
                    },
                to,
                given,
                own,
                spawned,
                stayed,
            } => {
                let mut root: Vec<_> = out(row).collect();
                if let Some(link) = link {
                    let id = world.component::<PrefabRoot>();
                    root.push((id.expect("a `PrefabRoot` was taken"), &**link));
                    root.sort_unstable_by_key(|&(component, _)| component);
                }
                let tops = taken.last().or(nodes.last());
                let root = Out {
                    entity: (tops.and_then(|top| top.parent))
                        .or_else(|| world.entity(*entity))
                        .unwrap_or(Entity::DEAD),
                    parent: None,
                    row: root,
                };
                let names = |ids: &[ComponentId]| {
                    let names = ids.iter().filter_map(|&id| world.components.name_of(id));
                    names.map(str::to_owned).collect()
                };
                let taken = taken.iter().chain(nodes);
                let mut taken = SavedTaken::new(saving, taken, instances, Some(root))?;
                taken.held(world, *entity, held.as_ref());
                // Without it, the undo takes out what the edit gave, and no more.
                let to = to.and_then(|prefab| {
                    let entity = *entity;
                    let link = saving.operation(&Operation::Link { entity, prefab });
                    link.ok().map(Box::new)
                });
                Action::Relink {
                    entity: entity.get(),
                    taken,
                    nodes: nodes.len(),
                    to,
                    given: names(given),
                    own: names(own),
                    spawned: spawned.iter().map(|id| id.get()).collect(),
                    stayed: saved_stayed(stayed),
                }
            }
            Self::Link {
                entity,
                column,
                unlike,
            } => {
                let &PrefabRoot(prefab) = column.vec::<PrefabRoot>().first().expect("an unlink's");
                let link = |entity, prefab| {
                    let link = saving.operation(&Operation::Link { entity, prefab })?;
                    Ok::<_, String>(Box::new(link))
                };
                let mut saved = Vec::with_capacity(unlike.len());
                for &Unlike { entity, how } in unlike {
                    let how = match how {
                        How::Gone => SavedHow::Gone,
                        How::Under(up) => SavedHow::Under(up.map(EntityId::get)),
                        How::Lacks(component) => match world.components.name_of(component) {
                            Some(name) => SavedHow::Lacks(name.to_owned()),
                            // No prefab gives a type that's gone.
                            None => continue,
                        },
                        How::Links(prefab) => SavedHow::Links(link(entity, prefab)?),
                    };
                    saved.push((entity.get(), how));
                }
                Action::Link {
                    link: link(*entity, prefab)?,
                    unlike: saved,
                }
            }
            Self::TakeOut { reparent, root } => Action::TakeOut {
                reparent: Box::new(saving.operation(reparent)?),
                root: root.get(),
            },
            Self::Model {
                entity,
                inner,
                nodes,
                stayed,
                held,
            } => {
                let model = inner.model().map(|model| vec![ModelRoot(model)]);
                let id = world.component::<ModelRoot>();
                let row = model.iter().zip(id).map(|(model, id)| {
                    let model: &dyn AnyColumn = model;
                    (id, model)
                });
                let root = Out {
                    entity: (nodes.last())
                        .and_then(|node| node.parent)
                        .unwrap_or(Entity::DEAD),
                    parent: None,
                    row: row.collect(),
                };
                let mut nodes = SavedTaken::new(saving, nodes, &[], Some(root))?;
                nodes.held(world, *entity, held.as_ref());
                Action::Model {
                    entity: entity.get(),
                    inner: Box::new(inner.saved(saving)?),
                    nodes,
                    stayed: saved_stayed(stayed),
                }
            }
            Self::Exclusive { .. } => unreachable!("the outermost, which `saved` takes apart"),
            Self::Lost(why) => return Err(why.to_string()),
        })
    }

    /// The model a change of a `ModelRoot` gives back.
    fn model(&self) -> Option<Model> {
        fn named(value: &Value) -> Option<Model> {
            match value {
                Value::Model(model) => Some(*model),
                Value::Struct(fields) => fields.iter().find_map(|(_, value)| named(value)),
                _ => None,
            }
        }
        match self {
            Self::Set {
                set: Operation::Set { value, .. },
                ..
            } => named(value),
            Self::Put { column, .. } => named(&column.value(0)),
            _ => None,
        }
    }
}

impl Saving<'_> {
    fn operation(&self, operation: &Operation) -> Result<Action, String> {
        let mut operation = operation.clone();
        let mut named = Vec::new();
        let mut place = 0;
        operation.references(|value| {
            if let Value::Entity(entity) = value
                && self.vacated.contains_key(entity)
            {
                named.push((place, handle(*entity)));
                *entity = Entity::DEAD;
            }
            place += 1;
        });
        match (self.encode)(&operation) {
            (_, Some(why)) => Err(why),
            (text, None) if named.is_empty() => Ok(Action::Apply(text)),
            (text, None) => Ok(Action::Naming(text, named)),
        }
    }
}

impl SavedTaken {
    /// `taken`, whose instances are `instances`, and `root`, the living entity they were under.
    fn new<'a>(
        saving: &Saving<'_>,
        taken: impl IntoIterator<Item = &'a Taken, IntoIter: Clone>,
        instances: &[(EntityId, Arc<Template>)],
        root: Option<Out<'_>>,
    ) -> Result<Self, String> {
        let world = saving.world;
        let taken = taken.into_iter();
        let rows = taken.clone().map(|taken| Out {
            entity: taken.entity,
            parent: taken.parent,
            row: out(&taken.row).collect(),
        });
        let rows: Vec<Out<'_>> = rows.chain(root).collect();
        // The next run has the prefabs' files, but not what they held as these were taken.
        let mut now = Expanding::default();
        let mut texts = Vec::new();
        let mut changed = Vec::new();
        let links = match instances {
            [] => HashMap::new(),
            _ => taken.clone().map(|taken| taken.id).zip(&rows).collect(),
        };
        for (at, (id, was)) in instances.iter().enumerate() {
            let out = links.get(id).copied().or(rows.last());
            let prefab = out.and_then(|out| prefab_of(world, out.row.iter().copied()));
            let template = prefab.and_then(|prefab| now.template(world, prefab).ok());
            if template.is_none_or(|now| !was.gives_as(&now)) {
                let mut kept = saving.texts.borrow_mut();
                if saving.full.get() && was.texts.iter().any(|text| !kept.contains(text)) {
                    changed.push(as_taken(*id));
                    continue;
                }
                let places = was.texts.iter().map(|text| {
                    let place = kept.iter().position(|kept| kept == text);
                    place.unwrap_or_else(|| {
                        kept.push(text.clone());
                        kept.len() - 1
                    })
                });
                texts.push((at, places.collect()));
            }
        }
        let mut saved = Self {
            ids: taken.clone().map(|taken| taken.id.get()).collect(),
            rows: SavedRows::new(world, &rows)?,
            instances: instances.iter().map(|(id, _)| id.get()).collect(),
            texts,
            changed,
        };
        for taken in taken {
            saved.held(world, taken.id, taken.held.as_ref());
        }
        Ok(saved)
    }

    /// Says so if the file of the model that `root` had nodes of, `held`, has changed since.
    fn held(&mut self, world: &World, root: EntityId, held: Option<&Held>) {
        if held.is_some_and(|held| world.has_changed(held)) {
            self.changed.push(format!(
                "entity {root} has its nodes as they were taken, without its model's file's \
                 changes since"
            ));
        }
    }

    /// `None` if it doesn't hold together. Fails with why the rows don't load.
    fn restore(
        self,
        with: &Restoring<'_>,
        changed: &mut Vec<String>,
    ) -> Option<Result<Given, String>> {
        let world = with.world;
        let mut rows = match self.rows.restore(with, changed)? {
            Ok(rows) => rows,
            Err(why) => return Some(Err(why)),
        };
        changed.extend(self.changed);
        let root = (rows.len() == self.ids.len() + 1).then(|| rows.pop().expect("one more").2);
        if rows.len() != self.ids.len() {
            return None;
        }
        let taken = self
            .ids
            .iter()
            .zip(rows)
            .map(|(&id, (entity, parent, row))| {
                let id = EntityId::new(id)?;
                let slot = world.meta.get(entity.index as usize)?;
                let kept = slot.location.is_none()
                    && slot.generation == entity.generation
                    && world.keeps_id(id);
                Some(Taken {
                    entity: kept.then_some(entity)?,
                    id,
                    parent,
                    held: world.held(model_of(world, &row)),
                    row,
                })
            });
        let taken = taken.collect::<Option<Vec<Taken>>>()?;
        // The build that took them out may have had other types. By the texts that made each.
        let mut then: HashMap<Vec<usize>, Expanding> = HashMap::new();
        let mut texts: HashMap<usize, Vec<usize>> = self.texts.into_iter().collect();
        let mut instances = Vec::new();
        let links: HashMap<EntityId, &Row> = match self.instances[..] {
            [] => HashMap::new(),
            _ => taken.iter().map(|taken| (taken.id, &taken.row)).collect(),
        };
        for (at, id) in self.instances.into_iter().enumerate() {
            let id = EntityId::new(id)?;
            let row = links.get(&id).copied().or(root.as_ref());
            let prefab = row.and_then(|row| prefab_of(world, out(row)));
            let texts = texts.remove(&at).unwrap_or_default();
            let kept: Option<Vec<_>> = (texts.iter())
                .map(|&text| with.texts.get(text)?.clone())
                .collect();
            let template = kept.zip(prefab).and_then(|(kept, prefab)| {
                let then = then.entry(texts);
                let then = then.or_insert_with(|| Expanding::earlier_with_texts(&kept));
                then.template(world, prefab).ok()
            });
            match template {
                Some(template) => instances.push((id, template)),
                None => changed.push(as_taken(id)),
            }
        }
        Some(Ok(Given {
            taken,
            instances,
            root,
        }))
    }
}

fn prefab_of<'a>(
    world: &World,
    mut row: impl Iterator<Item = (ComponentId, &'a dyn AnyColumn)>,
) -> Option<Prefab> {
    let link = world.component::<PrefabRoot>()?;
    let (_, column) = row.find(|&(component, _)| component == link)?;
    Some(column.vec::<PrefabRoot>()[0].0)
}

fn model_of(world: &World, row: &Row) -> Option<Model> {
    let root = world.component::<ModelRoot>()?;
    let (_, column) = row.iter().find(|&&(component, _)| component == root)?;
    Some(column.vec::<ModelRoot>()[0].0)
}

/// A row restored: its entity, that entity's parent, and its components.
pub(in crate::ecs) type Restored = (Entity, Option<Entity>, Row);

impl SavedRows {
    /// Components of living entities, by entity.
    ///
    /// Fails like [`new`](Self::new).
    pub(in crate::ecs) fn living(
        world: &World,
        rows: &BTreeMap<Entity, Row>,
    ) -> Result<Self, String> {
        let rows = rows.iter().map(|(&entity, row)| Out {
            entity,
            parent: None,
            row: out(row).collect(),
        });
        Self::new(world, &rows.collect::<Vec<_>>())
    }

    /// The entities it names by handle.
    pub(in crate::ecs) fn named(&self) -> impl Iterator<Item = Handle> {
        let parents = self.parents.iter().map(|&(_, up)| up);
        self.entities.iter().copied().chain(parents)
    }

    /// Fails like [`World::save_packed`], in words.
    fn new(world: &World, rows: &[Out<'_>]) -> Result<Self, String> {
        let parent = world.component::<Parent>();
        let parent = parent.expect("every world has registered `Parent`");
        let mut entities: Vec<Entity> = rows.iter().map(|out| out.entity).collect();
        let mut slots: HashMap<Entity, u32> = entities.iter().copied().zip(0..).collect();
        slots.remove(&Entity::DEAD);
        let mut parents = Vec::new();
        let mut placed = Vec::with_capacity(rows.len());
        for (at, out) in rows.iter().enumerate() {
            // Only links among the rows go in their world, so its hierarchy is one it had.
            let up = out.parent.map(|up| (up, slots.get(&up).copied()));
            let up = match up {
                Some((up, None)) => {
                    parents.push((at, handle(up)));
                    None
                }
                Some((_, slot)) => slot,
                None => None,
            };
            let columns = (out.row.iter()).filter(|&&(id, _)| id != parent || up.is_some());
            let row: Row = columns.map(|&(id, column)| (id, column.cloned())).collect();
            placed.push((up, row));
        }
        let mut aside = world.scratch();
        for (_, row) in &mut placed {
            for (_, column) in row {
                column.entities_mut(0, &mut |entity| {
                    if *entity == Entity::DEAD {
                        return;
                    }
                    let slot = *slots.entry(*entity).or_insert_with(|| {
                        entities.push(*entity);
                        entities.len() as u32 - 1
                    });
                    *entity = Entity {
                        index: slot,
                        generation: NonZeroU32::MIN,
                    };
                });
            }
        }
        let mut links = Vec::new();
        let mut placed = placed.into_iter();
        for slot in 0..entities.len() as u32 {
            let (up, row) = placed.next().unwrap_or_default();
            let entity = aside.take_slot();
            let id = EntityId::new(u64::from(slot) + 1).expect("past 0");
            aside.find_by_id(id, entity);
            aside.place(entity, id, row);
            links.extend(up.map(|up| (up, slot)));
        }
        for (up, slot) in links {
            aside.append(up, slot);
        }
        let mut bytes = Vec::new();
        let saved = aside.save_packed(&mut bytes, None, false);
        saved.map_err(|error| error.to_string())?;
        Ok(Self {
            entities: entities.into_iter().map(handle).collect(),
            rows: rows.len(),
            parents,
            world: base64::encode(&bytes),
        })
    }

    /// The rows, matched to the types as they are. What that changed goes in `changed`.
    ///
    /// `None` if it doesn't hold together. Fails with why the world doesn't load.
    pub(in crate::ecs) fn restore(
        self,
        with: &Restoring<'_>,
        changed: &mut Vec<String>,
    ) -> Option<Result<Vec<Restored>, String>> {
        let bytes = base64::decode(&self.world)?;
        let mut aside = with.world.scratch();
        let loaded = aside.load_packed_within(&bytes, with.opaque, &Budget::default());
        match loaded {
            Ok(changes) => changed.extend(changes.iter().map(|(change, _)| change.to_owned())),
            Err(error) => return Some(Err(error.to_string())),
        }
        if aside.meta.len() != self.entities.len() || self.rows > self.entities.len() {
            return None;
        }
        let entities: Vec<Entity> = self
            .entities
            .iter()
            .map(|&at| with.handles.of(at))
            .collect();
        let parent = aside.component::<Parent>()?;
        let mut parents: HashMap<usize, Entity> = (self.parents.iter())
            .map(|&(at, up)| (at, with.handles.of(up)))
            .collect();
        let rows = (0..self.rows).map(|at| {
            let mut row = aside.vacate(at as u32);
            for (_, column) in &mut row {
                column.entities_mut(0, &mut |entity| {
                    if *entity != Entity::DEAD {
                        *entity = entities[entity.index as usize];
                    }
                });
            }
            if let Some(up) = parents.remove(&at) {
                row.push((parent, Box::new(vec![Parent(up)])));
                row.sort_unstable_by_key(|&(component, _)| component);
            }
            let up = row.iter().find(|&&(component, _)| component == parent);
            let up = up.map(|(_, column)| column.vec::<Parent>()[0].0);
            (entities[at], up, row)
        });
        Some(Ok(rows.collect()))
    }
}

impl SavedInverse {
    /// The entities it names by handle, except those its text names, which the logs keep slots for.
    pub(in crate::ecs) fn named(&self) -> impl Iterator<Item = Handle> {
        let (mut rows, mut action) = (Vec::new(), &self.action);
        loop {
            action = match action {
                Action::Set { set, before } => {
                    rows.push(before);
                    set
                }
                Action::Turn { set, .. } => set,
                Action::Model { inner, nodes, .. } => {
                    rows.push(&nodes.rows);
                    inner
                }
                Action::Put { row, .. } => {
                    rows.push(row);
                    break;
                }
                Action::Restore { taken, .. } | Action::Relink { taken, .. } => {
                    rows.push(&taken.rows);
                    break;
                }
                Action::Apply(_)
                | Action::Naming(..)
                | Action::Uncreate(_)
                | Action::Link { .. }
                | Action::TakeOut { .. }
                | Action::Lost(_) => break,
            };
        }
        rows.into_iter().flat_map(SavedRows::named)
    }

    /// The inverse for `with`'s world. `None` for one that no inverse was saved as.
    pub(in crate::ecs) fn restore(self, with: &Restoring<'_>) -> Option<Inverse> {
        let world = with.world;
        let mut changed = self.changed;
        let mut undo = self.action.restore(with, &mut changed)?;
        if self.exclusive.len() > super::super::MAX_DEPTH as usize {
            return None;
        }
        for SavedExclusive { to, fields } in self.exclusive.into_iter().rev() {
            let mut excluded = Vec::with_capacity(fields.len());
            for (id, component, path) in fields {
                let field = (world.components.named(&component))
                    .and_then(|ty| world.components.exclusive(ty))
                    .filter(|field| *field == path);
                let Some(field) = field else {
                    let why = format!("`{component}.{path}` is no longer exclusive");
                    undo = Undo::Lost(why.into());
                    break;
                };
                excluded.push(Excluded {
                    entity: EntityId::new(id)?,
                    component: component.into(),
                    field,
                });
            }
            if let Undo::Lost(_) = undo {
                break;
            }
            undo = Undo::Exclusive {
                undo: Box::new(undo),
                excluded,
                to,
            };
        }
        let trues = self.trues.into_iter().filter_map(|(component, id)| {
            let ty = world.components.named(&component)?;
            world.components.exclusive(ty)?;
            Some((ty, EntityId::new(id)?))
        });
        let mut trues: Vec<_> = trues.collect();
        // Registration order may have changed, and exclude_again does a binary search.
        trues.sort_unstable();
        Some(Inverse {
            world: world.serial(),
            undo,
            trues,
            turned: None,
            changed,
        })
    }
}

impl Action {
    /// [`Undo::Lost`] for what this run can't undo with. `None` for what no undo was saved as.
    fn restore(self, with: &Restoring<'_>, changed: &mut Vec<String>) -> Option<Undo> {
        let world = with.world;
        let id = EntityId::new;
        let ids = |ids: Vec<u64>| ids.into_iter().map(id).collect::<Option<Vec<_>>>();
        let lost = |why: String| Some(Undo::Lost(why.into()));
        // The one component of a row, or why it was left out, which `changed` says.
        let one = |row: SavedRows, changed: &mut Vec<String>| {
            let rows = match row.restore(with, changed)? {
                Ok(rows) => rows,
                Err(why) => return Some(Err(why)),
            };
            let row = rows.into_iter().next()?.2;
            let one = row.into_iter().next();
            Some(one.ok_or_else(|| changed.join("; ")))
        };
        Some(match self {
            Self::Apply(text) => return operation(with, &text, Vec::new()),
            Self::Naming(text, named) => return operation(with, &text, named),
            Self::Set { set, before } => {
                let mut undo = set.restore(with, changed)?;
                match (&mut undo, one(before, changed)?) {
                    (Undo::Lost(_), _) => {}
                    (_, Err(why)) => return lost(why),
                    (Undo::Set { set, before, .. }, Ok((_, column))) => {
                        let Operation::Set { path, value, .. } = set else {
                            return None;
                        };
                        if path.is_empty() {
                            *value = column.value(0);
                        }
                        *before = holds_opaque(&column.value(0)).then_some(column);
                    }
                    _ => return None,
                }
                undo
            }
            Self::Turn {
                set,
                axis,
                was,
                to,
                left,
            } => {
                let mut undo = set.restore(with, changed)?;
                let left = Quat::from_array(left);
                if axis > 2 || !left.is_normalized() {
                    return None;
                }
                if let Undo::Set { angle, .. } = &mut undo {
                    *angle = Some(Angle {
                        axis,
                        was,
                        to,
                        left,
                    });
                }
                undo
            }
            Self::Put { entity, row } => match one(row, changed)? {
                Ok((component, column)) => Undo::Put {
                    entity: id(entity)?,
                    component,
                    column,
                },
                Err(why) => return lost(why),
            },
            Self::Uncreate(made) => {
                let made = ids(made)?;
                if made.is_empty() || made.iter().collect::<HashSet<_>>().len() != made.len() {
                    return None;
                }
                Undo::Uncreate(made)
            }
            Self::Link { link, unlike } => {
                let (entity, prefab) = match link.restore(with, changed)? {
                    Undo::Apply(Operation::Link { entity, prefab }) => (entity, prefab),
                    lost @ Undo::Lost(_) => return Some(lost),
                    _ => return None,
                };
                let mut found = Vec::with_capacity(unlike.len());
                for (entity, how) in unlike {
                    let how = match how {
                        SavedHow::Gone => How::Gone,
                        SavedHow::Under(None) => How::Under(None),
                        SavedHow::Under(Some(up)) => How::Under(Some(id(up)?)),
                        SavedHow::Lacks(name) => match world.components.named(&name) {
                            Some(component) => How::Lacks(component),
                            None => continue,
                        },
                        SavedHow::Links(link) => match link.restore(with, changed)? {
                            Undo::Apply(Operation::Link { prefab, .. }) => How::Links(prefab),
                            lost @ Undo::Lost(_) => return Some(lost),
                            _ => return None,
                        },
                    };
                    let entity = id(entity)?;
                    found.push(Unlike { entity, how });
                }
                Undo::Link {
                    entity,
                    column: Box::new(vec![PrefabRoot(prefab)]),
                    unlike: found,
                }
            }
            Self::TakeOut { reparent, root } => match reparent.restore(with, changed)? {
                Undo::Apply(reparent @ Operation::Reparent { .. }) => Undo::TakeOut {
                    reparent,
                    root: id(root)?,
                },
                lost @ Undo::Lost(_) => lost,
                _ => return None,
            },
            Self::Restore { taken, created } => match taken.restore(with, changed)? {
                Ok(given) if given.taken.is_empty() => return None,
                Ok(given) => Undo::Restore {
                    taken: given.taken,
                    created,
                    instances: given.instances,
                },
                Err(why) => return lost(why),
            },
            Self::Relink {
                entity,
                taken,
                nodes,
                to,
                given,
                own,
                spawned,
                stayed,
            } => match taken.restore(with, changed)? {
                Ok(Given {
                    mut taken,
                    instances,
                    root,
                }) => {
                    let nodes = taken.split_off(taken.len().checked_sub(nodes)?);
                    let mut row = root?;
                    let link = world.component::<PrefabRoot>();
                    let link = row.iter().position(|&(id, _)| Some(id) == link);
                    let types = |names: Vec<String>| {
                        let types = names.iter().map(|name| world.components.named(name));
                        types.flatten().collect()
                    };
                    let to = match to.map(|to| to.restore(with, changed)) {
                        Some(Some(Undo::Apply(Operation::Link { prefab, .. }))) => Some(prefab),
                        _ => None,
                    };
                    Undo::Relink {
                        entity: id(entity)?,
                        put: Linked {
                            link: link.map(|at| row.remove(at).1),
                            held: world
                                .held(model_of(world, &row))
                                .filter(|_| !nodes.is_empty()),
                            row,
                            taken,
                            nodes,
                            instances,
                        },
                        to,
                        given: types(given),
                        own: types(own),
                        spawned: ids(spawned)?,
                        stayed: restored_stayed(stayed)?,
                    }
                }
                Err(why) => return lost(why),
            },
            Self::Model {
                entity,
                inner,
                nodes,
                stayed,
            } => match nodes.restore(with, changed)? {
                Ok(Given { taken: nodes, .. }) => match inner.restore(with, changed)? {
                    lost @ Undo::Lost(_) => lost,
                    inner => Undo::Model {
                        entity: id(entity)?,
                        held: world.held(inner.model()),
                        inner: Box::new(inner),
                        nodes,
                        stayed: restored_stayed(stayed)?,
                    },
                },
                Err(why) => return lost(why),
            },
            Self::Lost(why) => return lost(why),
        })
    }
}

/// What applies the operation `text` gives. The entities its values name at the places of `named`
/// are vacated ones.
fn operation(with: &Restoring<'_>, text: &str, named: Vec<(usize, Handle)>) -> Option<Undo> {
    let (mut op, why) = (with.decode)(text)?;
    if let Some(why) = why {
        return Some(Undo::Lost(why.into()));
    }
    let named: HashMap<usize, Handle> = named.into_iter().collect();
    let (mut place, mut gone) = (0, None);
    op.references(|value| {
        if let Some(&vacated) = named.get(&place) {
            *value = Value::Entity(with.handles.of(vacated));
        } else if let Value::EntityId(id) = *value {
            match with.world.entity(id) {
                Some(entity) => *value = Value::Entity(entity),
                None => gone = Some(id),
            }
        }
        place += 1;
    });
    if let Some(id) = gone {
        let why = format!("it names entity {id}, which is gone");
        return Some(Undo::Lost(why.into()));
    }
    match op {
        Operation::Create { .. } | Operation::Duplicate { .. } | Operation::Revert { .. } => None,
        Operation::Set { .. } => Some(Undo::Set {
            set: op,
            before: None,
            kept: None,
            angle: None,
        }),
        _ => Some(Undo::Apply(op)),
    }
}

/// The refusal of an undo or redo that a restart couldn't keep, for `why`.
pub(super) fn lost(why: &str) -> Error {
    Error::new(
        codes::OPS_LOST,
        format!("a restart couldn't keep what it needs: {why}"),
    )
}
