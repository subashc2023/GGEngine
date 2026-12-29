//! What tells two worlds apart, like their hashes' content does.
//!
//! - The first differing entity, component and field: where a replay diverged.
//! - A world written a field a line, so two machines' dumps diff to the field where they part.

#[cfg(feature = "dev")]
use std::cell::LazyCell;
#[cfg(feature = "dev")]
use std::collections::{HashMap, HashSet};

#[cfg(feature = "dev")]
use gg_core::Result;

#[cfg(feature = "dev")]
use super::ops::Operation;
#[cfg(feature = "dev")]
use super::scene::{Cut, Expanding};
use super::{Entity, EntityId, World};
#[cfg(feature = "dev")]
use crate::ModelNode;
use crate::reflect::text;
use crate::reflect::{self, Value};

/// Where two worlds first differ, as [`World::difference`] finds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Difference {
    /// The entity, by its ID.
    pub entity: EntityId,
    /// Its component's type, by name; `None` where only one world has the entity.
    pub component: Option<String>,
    /// The field's path, as [`World::get_field`] reads it. Empty for the whole component, like
    /// where only one world has the component.
    pub path: String,
    /// The field's value in the world `difference` was called on; `None` if it lacks the entity
    /// or component.
    pub ours: Option<Value>,
    /// The field's value in the other world.
    pub theirs: Option<Value>,
}

/// A [`Difference`] as a diagnostic writes it, by [`Difference::written`].
pub struct Written {
    /// The component's field as [`reflect::join`] writes it; empty where only one world has the
    /// entity.
    pub field: String,
    /// Where the difference is: the entity's ID and its field, if any.
    pub at: String,
    /// The value in the world `difference` was called on, as recordings write values; `none`
    /// without the component. For an entity only one world has, it is `alive` or `none`.
    pub ours: String,
    /// The same in the other world.
    pub theirs: String,
}

impl Difference {
    /// The difference as a diagnostic writes it. `ours` is the world [`World::difference`] was
    /// called on.
    #[doc(hidden)]
    pub fn written(&self, ours: &World, theirs: &World) -> Written {
        let entity = self.entity;
        let Some(component) = &self.component else {
            let alive = |world: &World| {
                let alive = world.entity(entity).is_some();
                if alive { "alive" } else { "none" }.to_owned()
            };
            return Written {
                field: String::new(),
                at: entity.to_string(),
                ours: alive(ours),
                theirs: alive(theirs),
            };
        };
        let value = |value: &Option<Value>, world: &World| {
            let mut written = String::new();
            match value {
                Some(value) => text::write_folded(&mut written, value, world),
                None => written.push_str("none"),
            }
            written
        };
        let field = reflect::join(component, &self.path);
        Written {
            at: format!("{entity}'s `{field}`"),
            field,
            ours: value(&self.ours, ours),
            theirs: value(&self.theirs, theirs),
        }
    }
}

impl World {
    /// The first place this world's content and `other`'s differ, as their hashes'
    /// [`content`](crate::ecs::WorldHash::content) tells them apart.
    ///
    /// The walk goes by entity ID, component type name, then fields in declared order, down
    /// through structs, lists, arrays and vectors. How values compare:
    ///
    /// - Options, variants and quaternions compare whole, because paths take them whole.
    /// - Floats compare by bits, every NaN as one, -0.0 apart from 0.0.
    /// - An entity compares by its ID in each world, or none if dead there.
    /// - Opaque values compare as equal.
    ///
    /// An entity in only one world differs, even without components. The content leaves such an
    /// entity to the layout. `None` where nothing differs, though layouts (where entities sit,
    /// where ID streams are) may differ.
    ///
    /// It reads by name and allocates, because it is for a replay that has diverged.
    pub fn difference(&self, other: &World) -> Option<Difference> {
        let _zone = gg_core::zone!();
        let mut ids: Vec<EntityId> = ids(self).chain(ids(other)).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().find_map(|id| differs(id, self, other))
    }

    /// The operations taking this world from what scene `old` held to what `new` holds.
    ///
    /// They serve, for example, when a scene file a game loaded is saved while it runs:
    ///
    /// - an entity the file now holds is created; one it no longer holds is deleted with its
    ///   descendants, except what the file holds, which goes back to the file's parent;
    /// - a component the file gives is added, and one it takes away is removed;
    /// - each field it changes is set, in the order [`difference`](Self::difference) walks them;
    /// - a parent it changes is changed.
    ///
    /// What the world holds already (a game's own change) is left out. So is an entity the file
    /// held that the world has since deleted, which [`scene_left_out`](Self::scene_left_out)
    /// lists. The world keeps what the file doesn't change. What the world made of its own data,
    /// such as a generated map's tiles, counts as a scene saves it: as not made.
    ///
    /// New entities come first, alone, as [`SceneEdit::Creates`], so the rest may hold them once
    /// made. The caller applies them and asks again until it gets the rest, as
    /// [`SceneEdit::Changes`]. Creates can come several times, because an entity under one that a
    /// link gives is created once that link is applied. Changed instance links also come first:
    ///
    /// - a removed link unlinks the instance, and so does dropping one with an entity of its that
    ///   the file holds itself. The rest then sets or deletes its entities as the file holds them.
    /// - a given or changed link first deletes the world's own entities holding the IDs the
    ///   prefab gives, as an unlink leaves them. One with a link of its own is unlinked before, if
    ///   that link gives an entity the file holds itself. Entities no link gives move out from
    ///   under those and from under the old link's, then back under the new link's. The rest then
    ///   treats the instance's root and link-given entities as without `old`, because the world
    ///   holds them as the link gave them. An entity of the old link's that the file now holds
    ///   itself is created again.
    ///
    /// Without `old`, the world's entities stand for what the file held, as when a scene opens.
    /// Then each field of `new`'s entities that the world holds otherwise is set, and nothing is
    /// removed or deleted. For an `old` that no longer loads, ask
    /// [`scene_edit_past`](Self::scene_edit_past).
    ///
    /// Fails like [`load_scene`](Self::load_scene) for `new` and `old`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_edit(&self, old: Option<&str>, new: &str) -> Result<SceneEdit> {
        self.scene_edit_past(old, &[], new)
    }

    /// [`scene_edit`](Self::scene_edit) from what still reads of the file's old text, without `cut`
    /// ([`scene_readable`](Self::scene_readable)).
    ///
    /// The file changed what was cut, because `new` loads and can't hold it. So what `new` holds
    /// there applies, even where it holds nothing or a default.
    ///
    /// Fails like `scene_edit`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_edit_past(&self, old: Option<&str>, cut: &[Cut], new: &str) -> Result<SceneEdit> {
        let _zone = gg_core::zone!();
        let mut cuts: HashMap<EntityId, Vec<&Cut>> = HashMap::new();
        for cut in cut {
            cuts.entry(cut.entity).or_default().push(cut);
        }
        let cut_of = |id: EntityId| cuts.get(&id).into_iter().flatten().copied();
        let cut_whole = |id: EntityId, component: &str| {
            cut_of(id).any(|cut| cut.component == component && cut.path.is_empty())
        };
        let mut before = self.emptied();
        if let Some(old) = old {
            before.load_scene(old)?;
        }
        let mut after = self.emptied();
        after.load_scene(new)?;
        // The entities instances give. They come and go with their roots' links.
        let given_after = given(&after)?;
        let given_now = given(self)?;
        let parent_id = |world: &World, entity: Entity| {
            let parent = world.parent(entity).expect("alive");
            parent.map(|parent| world.id(parent).expect("a parent is alive"))
        };
        let mut order: Vec<EntityId> = scene_ids(&after).collect();
        // Each parent before its children, then by ID.
        let depth = |id: &EntityId| {
            let mut entity = after.entity(*id).expect("alive");
            let mut depth = 0;
            while let Some(parent) = after.parent(entity).expect("alive") {
                entity = parent;
                depth += 1;
            }
            depth
        };
        order.sort_unstable_by_key(|id| (depth(id), *id));
        let (mut unlinks, mut creates, mut back) = (Vec::new(), Vec::new(), Vec::new());
        let mut made = Vec::new();
        let link = |world: &World, entity: Option<Entity>| world.get_field(entity?, LINK, "").ok();
        // A prefab's value names only the prefab, in any world it's read in.
        let same_link = |a: &Option<Value>, b: &Option<Value>| match (a, b) {
            (Some(a), Some(b)) => same(a, self, b, &after),
            (a, b) => a.is_none() && b.is_none(),
        };
        // Whether the file holds the entity itself, not through a link.
        let own = |id: &EntityId| after.entity(*id).is_some() && !given_after.contains(id);
        // What the old file's links gave and the new one holds itself, where it gives their roots
        // other links. Those take it out, so it's made again.
        let mut remade = HashSet::new();
        let mut expanding = Expanding::default();
        for &id in &order {
            let Some(entity) = before.entity(id) else {
                continue;
            };
            let linked = link(&after, after.entity(id));
            if linked.is_none() || same_link(&link(&before, Some(entity)), &linked) {
                continue;
            }
            if let Some(instance) = before.instance(entity, &mut expanding)? {
                remade.extend(instance.ids[1..].iter().copied().filter(own));
            }
        }
        // An instance that goes with what the file drops, while it holds one of its entities itself,
        // is unlinked. The rest then deletes it and keeps that one.
        let dropped: HashSet<EntityId> = scene_ids(&before)
            .filter(|id| after.entity(*id).is_none() && !given_now.contains(id))
            .collect();
        let under_dropped = |mut at: Entity| loop {
            if dropped.contains(&self.id(at).expect("alive")) {
                break true;
            }
            match self.parent(at).expect("alive") {
                Some(up) => at = up,
                None => break false,
            }
        };
        if !dropped.is_empty() {
            let linked = self.query::<(Entity, &crate::PrefabRoot)>();
            let linked = linked.filter(|&(entity, _)| under_dropped(entity));
            let linked = linked.map(|(entity, _)| (self.id(entity).expect("alive"), entity));
            let linked = linked.filter(|(id, _)| !given_now.contains(id));
            let mut linked: Vec<_> = linked
                .filter(|(id, _)| after.entity(*id).is_none())
                .collect();
            linked.sort_unstable_by_key(|&(id, _)| id);
            for (id, entity) in linked {
                let instance = self.instance(entity, &mut expanding)?;
                if instance.is_some_and(|instance| instance.ids[1..].iter().any(own)) {
                    unlinks.push(Operation::Unlink { entity: id });
                }
            }
        }
        // Unlinks of the world's own entities that a link giving `to_give` deletes, where the file
        // holds something itself that their own links give. It would go with them.
        let keeping = |to_give: &[EntityId], expanding: &mut Expanding| -> Result<Vec<Operation>> {
            let mut first = Vec::new();
            for id in to_give.iter().skip(1).filter(|id| !given_now.contains(id)) {
                let Some(entity) = self.entity(*id) else {
                    continue;
                };
                let instance = self.instance(entity, expanding)?;
                if instance.is_some_and(|instance| instance.ids[1..].iter().any(own)) {
                    first.push(Operation::Unlink { entity: *id });
                }
            }
            Ok(first)
        };
        for &id in &order {
            if given_after.contains(&id) {
                continue;
            }
            let linked = link(&after, after.entity(id));
            if let Some(entity) = self.entity(id) {
                // It takes no link while an instance gives it. That instance's changes first.
                if given_now.contains(&id) {
                    continue;
                }
                // A link the file changes is taken first, so the rest may set what the prefab
                // gives.
                let was = match old {
                    Some(_) if !cut_whole(id, LINK) => link(&before, before.entity(id)),
                    _ => link(self, Some(entity)),
                };
                let now = link(self, Some(entity));
                let component = || reflect::Ident::from(LINK);
                if same_link(&was, &linked) || same_link(&now, &linked) {
                    continue;
                }
                let Some(value) = linked else {
                    // Its entities stay its own. The rest sets or deletes them as the file holds
                    // them.
                    unlinks.push(Operation::Unlink { entity: id });
                    continue;
                };
                let giving = self.instance(entity, &mut expanding)?;
                let giving = giving.map_or_else(Vec::new, |instance| instance.ids);
                // A link that only the world has may give what the file holds itself, by both its
                // texts. An unlink first keeps that.
                let keeps = |id: &EntityId| own(id) && !remade.contains(id);
                if giving.iter().skip(1).any(keeps) {
                    unlinks.push(Operation::Unlink { entity: id });
                    continue;
                }
                let to_give = after.instance(after.entity(id).expect("alive"), &mut expanding)?;
                let to_give = to_give.expect("linked").ids;
                let first = keeping(&to_give, &mut expanding)?;
                if !first.is_empty() {
                    unlinks.extend(first);
                    continue;
                }
                let (out, held, again) =
                    self.cleared_for(&giving, &to_give, &given_now, &before, &after);
                creates.extend(out);
                creates.extend(held);
                creates.push(match now {
                    Some(_) => Operation::Set {
                        entity: id,
                        component: component(),
                        path: String::new(),
                        value,
                    },
                    None => Operation::Add {
                        entity: id,
                        component: component(),
                        value,
                    },
                });
                creates.extend(again);
                continue;
            }
            if before.entity(id).is_some() && !remade.contains(&id) {
                continue;
            }
            let b = after.entity(id).expect("alive");
            let parent = parent_id(&after, b);
            // Skipped under an entity the game deleted: the world moved on.
            if parent.is_some_and(|parent| self.entity(parent).is_none() && !made.contains(&parent))
            {
                continue;
            }
            // The world may hold what its prefab gives, as an unlink left it, though not its root.
            let mut again = Vec::new();
            if let Some(instance) = after.instance(b, &mut expanding)? {
                let first = keeping(&instance.ids, &mut expanding)?;
                if !first.is_empty() {
                    unlinks.extend(first);
                    continue;
                }
                let (out, held, back) =
                    self.cleared_for(&[], &instance.ids, &given_now, &before, &after);
                creates.extend(out);
                creates.extend(held);
                again = back;
            }
            made.push(id);
            // Created with its link, so the entities its prefab gives come with it.
            let components = linked.map(|value| (reflect::Ident::from(LINK), value));
            creates.push(Operation::Create {
                entity: Some(id),
                parent,
                components: components.into_iter().collect(),
            });
            creates.extend(again);
            // What the change moved out from under one made again goes back.
            if remade.contains(&id) {
                let under = after.children(b).expect("alive");
                let under = under.map(|child| after.id(child).expect("alive"));
                let under = under.filter(|child| own(child) && !given_now.contains(child));
                back.extend(
                    under
                        .filter(|child| self.entity(*child).is_some())
                        .map(|child| Operation::Reparent {
                            entity: child,
                            parent: Some(id),
                        }),
                );
            }
        }
        // Unlinks first, alone, so the other links' changes may move what they leave.
        if !unlinks.is_empty() {
            return Ok(SceneEdit::Creates(unlinks));
        }
        creates.append(&mut back);
        if !creates.is_empty() {
            return Ok(SceneEdit::Creates(creates));
        }
        // The world's links now match the file's, and what they give comes and goes with them. An
        // entity the file gave through a link the world has since dropped is the world's own.
        // Roots of instances whose links the file changed and the world took, with the entities
        // those links give now. The world holds them as the links gave them, so each stands for
        // what the file held, like without `old`.
        let mut relinked = remade;
        if old.is_some() {
            for &id in &order {
                let (Some(b), Some(entity)) = (after.entity(id), self.entity(id)) else {
                    continue;
                };
                let linked = link(&after, Some(b));
                if same_link(&link(&before, before.entity(id)), &linked)
                    || !same_link(&link(self, Some(entity)), &linked)
                {
                    continue;
                }
                relinked.insert(id);
                if let Some(instance) = after.instance(b, &mut expanding)? {
                    relinked.extend(instance.ids[1..].iter().copied());
                }
            }
        }
        // The entities the file no longer holds.
        let mut gone: Vec<EntityId> = scene_ids(&before)
            .filter(|&id| after.entity(id).is_none() && self.entity(id).is_some())
            .filter(|id| !given_now.contains(id))
            .collect();
        gone.sort_unstable();
        // Whether `at` goes as they're deleted: it's one of them or under one, with no entity of
        // the file's own between. What the file holds goes under none that does.
        let goes = |mut at: Entity| loop {
            let id = self.id(at).expect("alive");
            if gone.binary_search(&id).is_ok() {
                break true;
            }
            if after.entity(id).is_some() && !given_now.contains(&id) {
                break false;
            }
            match self.parent(at).expect("alive") {
                Some(up) => at = up,
                None => break false,
            }
        };
        let mut operations = Vec::new();
        for &id in &order {
            // Skipped if deleted since: the world moved on.
            let Some(entity) = self.entity(id) else {
                continue;
            };
            let b = after.entity(id).expect("alive");
            // What the file held of the entity; without `old`, the world's.
            let (held, a, ours) = match old {
                Some(_) if !relinked.contains(&id) => (&before, before.entity(id), false),
                _ => (self, Some(entity), true),
            };
            let mut names: Vec<&str> = components(&after, b).collect();
            if old.is_some() {
                let a = before.entity(id);
                names.extend(a.into_iter().flat_map(|a| components(&before, a)));
            }
            names.extend(cut_of(id).map(|cut| &*cut.component));
            names.retain(|&name| name != PARENT);
            names.sort_unstable();
            names.dedup();
            for name in names {
                let whole = cut_whole(id, name);
                let was = a.filter(|_| !whole);
                let was = was.and_then(|a| held.get_field(a, name, "").ok());
                let saved = |value| match self.component_named(name) {
                    Some(component) => self.saved_value(entity, component, value),
                    None => value,
                };
                let was = if ours { was.map(saved) } else { was };
                let is = after.get_field(b, name, "").ok();
                let now = self.get_field(entity, name, "").ok();
                let component = || reflect::Ident::from(name.to_owned());
                // What the file has now where its old text was cut. A field its type no longer has
                // has nothing.
                let cut = cut_of(id).filter(|cut| cut.component == name);
                let cut: Vec<(&str, Value)> = cut
                    .filter_map(|Cut { path, .. }| {
                        let value = after.get_field(b, name, path).ok()?;
                        Some((&**path, value))
                    })
                    .collect();
                match (was, is, now) {
                    (was, None, Some(_)) if whole || was.is_some() => {
                        operations.push(Operation::Remove {
                            entity: id,
                            component: component(),
                        });
                    }
                    // Added unless the game took away what the file holds as the file held it.
                    (was, Some(is), None)
                        if was.as_ref().is_none_or(|was| !same(was, held, &is, &after))
                            || !cut.is_empty() =>
                    {
                        operations.push(Operation::Add {
                            entity: id,
                            component: component(),
                            value: rehome(&is, &after, self),
                        });
                    }
                    (None, Some(is), Some(now))
                        if !same(&now, self, &is, &after)
                            && !same(&saved(now.clone()), self, &is, &after) =>
                    {
                        operations.push(Operation::Set {
                            entity: id,
                            component: component(),
                            path: String::new(),
                            value: rehome(&is, &after, self),
                        });
                    }
                    (Some(was), Some(is), Some(now)) => {
                        let mut changed = Vec::new();
                        changes(&was, held, &is, &after, String::new(), &mut changed);
                        for (path, value) in cut {
                            if changed.iter().all(|(at, _)| at != path) {
                                changed.push((path.to_owned(), value));
                            }
                        }
                        // An entity made again has its old ID, but what held it holds none: one
                        // that a changed link gives, or that a prefab's file dropped and gave back.
                        if self.holds_dead(&now) {
                            let mut lost = Vec::new();
                            self.dead_in(&now, &is, &after, String::new(), &mut lost);
                            lost.retain(|(path, _)| changed.iter().all(|(at, _)| at != path));
                            changed.append(&mut lost);
                        }
                        // What the world made is as a scene saves it, which leaves out whole fields.
                        let saved = LazyCell::new(|| match saved(now.clone()) {
                            Value::Struct(fields) => fields,
                            _ => Vec::new(),
                        });
                        for (path, value) in changed {
                            let holds = |held: &Value| same(held, self, &value, &after);
                            let now = self.get_field(entity, name, &path).ok();
                            if now.is_some_and(|now| holds(&now))
                                || (saved.iter()).any(|(field, it)| **field == *path && holds(it))
                            {
                                continue;
                            }
                            operations.push(Operation::Set {
                                entity: id,
                                component: component(),
                                path,
                                value: rehome(&value, &after, self),
                            });
                        }
                    }
                    _ => {}
                }
            }
            let mut parent = parent_id(&after, b);
            let there = |parent: Option<EntityId>| {
                parent.is_none_or(|parent| self.entity(parent).is_some())
            };
            let mut moved = a.is_none_or(|a| parent_id(held, a) != parent)
                || (cut_whole(id, PARENT) && !given_now.contains(&id));
            let then = match parent.filter(|_| moved && there(parent)) {
                Some(parent) => self.entity(parent),
                None if moved && parent.is_none() => None,
                None => self.parent(entity).expect("alive"),
            };
            if !given_now.contains(&id) && then.is_some_and(goes) {
                moved = true;
                // The nearest that stays, where the world deleted the file's parent, or it goes too.
                while parent.is_some_and(|parent| self.entity(parent).is_none_or(goes)) {
                    let up = parent.and_then(|parent| after.entity(parent));
                    parent = parent_id(&after, up.expect("a parent is alive"));
                }
            }
            if moved && there(parent) && parent_id(self, entity) != parent {
                operations.push(Operation::Reparent { entity: id, parent });
            }
        }
        // An entity gone that will be under another of them, once the reparents above have moved
        // what they move, is left out: it goes with that one.
        let moved: HashMap<EntityId, Option<EntityId>> = (operations.iter())
            .filter_map(|operation| match operation {
                Operation::Reparent { entity, parent } => Some((*entity, *parent)),
                _ => None,
            })
            .collect();
        let parent_then = |id: EntityId| match moved.get(&id) {
            Some(&parent) => parent,
            None => parent_id(self, self.entity(id).expect("alive")),
        };
        let under_gone = |id: EntityId| {
            let mut at = id;
            // The file's parents and the world's can make a ring together, which the reparent that
            // would close it is refused for.
            let mut passed = HashSet::new();
            while let Some(up) = parent_then(at).filter(|&up| passed.insert(up)) {
                if gone.binary_search(&up).is_ok() {
                    return true;
                }
                at = up;
            }
            false
        };
        let deletes: Vec<Operation> = (gone.iter().copied())
            .filter(|&id| !under_gone(id))
            .map(|entity| Operation::Delete { entity })
            .collect();
        operations.extend(deletes);
        Ok(SceneEdit::Changes(operations))
    }

    /// Whether `value`, one of this world's, holds an entity that's gone.
    #[cfg(feature = "dev")]
    fn holds_dead(&self, value: &Value) -> bool {
        match value {
            &Value::Entity(held) => self.id(held).is_none(),
            Value::Option(Some(held)) => self.holds_dead(held),
            Value::List(held) => held.iter().any(|held| self.holds_dead(held)),
            Value::Struct(held) | Value::Variant(_, held) => {
                held.iter().any(|(_, held)| self.holds_dead(held))
            }
            _ => false,
        }
    }

    /// Each path under `path` where `now`, a value of this world, holds a dead entity and `is`, of
    /// `after`, one whose ID an entity here has, with `is`'s value.
    #[cfg(feature = "dev")]
    fn dead_in(
        &self,
        now: &Value,
        is: &Value,
        after: &World,
        path: String,
        out: &mut Vec<(String, Value)>,
    ) {
        match (now, is) {
            (&Value::Entity(held), &Value::Entity(named)) => {
                let there = after.id(named).is_some_and(|id| self.entity(id).is_some());
                if self.id(held).is_none() && there {
                    out.push((path, is.clone()));
                }
            }
            (Value::Option(Some(held)), Value::Option(Some(named))) => {
                let mut found = Vec::new();
                self.dead_in(held, named, after, String::new(), &mut found);
                if !found.is_empty() {
                    out.push((path, is.clone()));
                }
            }
            (Value::Struct(held), Value::Struct(named)) if same_names(held, named) => {
                for ((name, held), (_, named)) in held.iter().zip(named) {
                    self.dead_in(held, named, after, reflect::join(&path, name), out);
                }
            }
            (Value::List(held), Value::List(named)) if held.len() == named.len() => {
                for (i, (held, named)) in held.iter().zip(named).enumerate() {
                    self.dead_in(held, named, after, format!("{path}[{i}]"), out);
                }
            }
            (Value::Variant(m, held), Value::Variant(n, named))
                if m == n && same_names(held, named) =>
            {
                let mut found = Vec::new();
                for ((_, held), (_, named)) in held.iter().zip(named) {
                    self.dead_in(held, named, after, String::new(), &mut found);
                }
                if !found.is_empty() {
                    out.push((path, is.clone()));
                }
            }
            _ => {}
        }
    }

    /// The moves out, the deletes and the moves back around a change of an instance's link.
    ///
    /// `giving` and `to_give` are the IDs the old and the new link give, each root's first. The
    /// change takes out what the old link gives, with what's under it, and needs the IDs the new
    /// one gives free.
    ///
    /// - Moves out: each entity under one of those that no link gives goes to the nearest ancestor
    ///   that stays, so it isn't deleted.
    /// - Deletes: the world's own entities that hold the IDs `to_give`, as an unlink leaves them.
    /// - Moves back: each goes under the entity with its old parent's ID, if the new link gives
    ///   one, or else under the parent `after` gives it, if the new link gives that. The rest stay
    ///   out.
    ///
    /// Moving back one that the root is under, or is created under, would close a ring. It stays
    /// out where `after` gives it another parent than `before`, because the rest of the edit then
    /// moves it there. Otherwise nothing would, so it moves back and the edit is refused.
    #[cfg(feature = "dev")]
    fn cleared_for(
        &self,
        giving: &[EntityId],
        to_give: &[EntityId],
        given_now: &HashSet<EntityId>,
        before: &World,
        after: &World,
    ) -> (Vec<Operation>, Vec<Operation>, Vec<Operation>) {
        let id_of = |entity: Entity| self.id(entity).expect("alive");
        let up = |entity: Entity| self.parent(entity).expect("alive");
        // A model's nodes and an instance's entities go with their root: no operation moves them.
        let is_node = |entity: Entity| self.get::<ModelNode>(entity).is_some();
        let bound = |entity: Entity| is_node(entity) || given_now.contains(&id_of(entity));
        // The root, or where it isn't there yet, the nearest ancestor `after` gives it that is.
        let root = to_give.first().and_then(|root| after.entity(*root));
        let mut filed = std::iter::successors(root, |&at| after.parent(at).expect("alive"));
        let root = filed.find_map(|at| self.entity(after.id(at).expect("alive")));
        let over_root: HashSet<Entity> = std::iter::successors(root, |&at| up(at)).collect();
        let given: HashSet<EntityId> = giving.iter().skip(1).copied().collect();
        let to_give: HashSet<EntityId> = to_give.iter().skip(1).copied().collect();
        let gives = |id: &EntityId| to_give.contains(id);
        let alive = |id: &&EntityId| self.entity(**id).is_some();
        let mut held: Vec<EntityId> = to_give.difference(&given).filter(alive).copied().collect();
        held.sort_unstable();
        // The change takes out what's still in its place under the root, not what code moved away.
        let in_place = |id: &&EntityId| {
            let mut above = up(self.entity(**id).expect("alive"));
            while let Some(entity) = above.filter(|&up| is_node(up) || given.contains(&id_of(up))) {
                above = up(entity);
            }
            above.map(id_of) == giving.first().copied()
        };
        let mut leaving: Vec<EntityId> = given
            .iter()
            .filter(alive)
            .filter(in_place)
            .copied()
            .collect();
        leaving.extend(&held);
        leaving.sort_unstable();
        let leaves = |id: &EntityId| leaving.binary_search(id).is_ok();
        let goes = |mut at: Entity| loop {
            match up(at) {
                _ if leaves(&id_of(at)) => break true,
                Some(above) if bound(at) => at = above,
                _ => break false,
            }
        };
        let (mut out, mut back) = (Vec::new(), Vec::new());
        for &from in &leaving {
            let from_entity = self.entity(from).expect("alive");
            // What's under those that go with their root moves out too.
            let mut moved = Vec::new();
            let mut next: Vec<Entity> = self.children(from_entity).expect("alive").collect();
            while let Some(child) = next.pop() {
                if leaves(&id_of(child)) {
                    continue;
                }
                match bound(child) {
                    true => next.extend(self.children(child).expect("alive")),
                    false => moved.push(id_of(child)),
                }
            }
            moved.sort_unstable();
            let mut stays = up(from_entity);
            while let Some(entity) = stays.filter(|&up| is_node(up) || goes(up)) {
                stays = up(entity);
            }
            for entity in moved {
                out.push(Operation::Reparent {
                    entity,
                    parent: stays.map(id_of),
                });
                let filed_in = |file: &World| {
                    let parent = file.parent(file.entity(entity)?).expect("alive");
                    Some(parent.and_then(|parent| file.id(parent)))
                };
                let filed = filed_in(after);
                let parent = Some(from).filter(gives).or(filed.flatten().filter(gives));
                let moved = self.entity(entity).expect("alive");
                let placed = over_root.contains(&moved) && filed != filed_in(before);
                if parent.is_some() && !placed {
                    back.push(Operation::Reparent { entity, parent });
                }
            }
        }
        // One under another, perhaps through those that go with their root, goes with it.
        let deletes = held.iter().filter(|&&id| {
            let mut above = up(self.entity(id).expect("alive"));
            while let Some(entity) = above.filter(|&up| bound(up) && !leaves(&id_of(up))) {
                above = up(entity);
            }
            above.is_none_or(|above| held.binary_search(&id_of(above)).is_err())
        });
        let deletes = deletes
            .map(|&entity| Operation::Delete { entity })
            .collect();
        (out, deletes, back)
    }

    /// The entities scene `new` holds otherwise than `old` that the world has deleted since.
    ///
    /// [`scene_edit`](Self::scene_edit) leaves them out. They come in ID order, each with the
    /// [`Name`](crate::Name) the file gives it.
    ///
    /// - What was `cut` from `old` counts as held otherwise
    ///   ([`scene_edit_past`](Self::scene_edit_past)).
    /// - Asked once the edit applied, the list also has each new entity left out under a deleted
    ///   one.
    /// - The entities a prefab's instance gives are left to its root.
    ///
    /// Fails like [`load_scene`](Self::load_scene) for `new` and `old`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_left_out(
        &self,
        old: &str,
        cut: &[Cut],
        new: &str,
    ) -> Result<Vec<(EntityId, Option<String>)>> {
        let _zone = gg_core::zone!();
        let mut before = self.emptied();
        before.load_scene(old)?;
        let mut after = self.emptied();
        after.load_scene(new)?;
        let given = given(&after)?;
        let cut: HashSet<EntityId> = cut.iter().map(|cut| cut.entity).collect();
        let mut left: Vec<EntityId> = scene_ids(&after)
            .filter(|&id| self.entity(id).is_none() && !given.contains(&id))
            .filter(|id| {
                cut.contains(id)
                    || before.entity(*id).is_none()
                    || differs(*id, &before, &after).is_some()
            })
            .collect();
        left.sort_unstable();
        let named = |id: EntityId| {
            let entity = after.entity(id).expect("alive");
            (
                id,
                after.get::<crate::Name>(entity).map(|name| name.0.clone()),
            )
        };
        Ok(left.into_iter().map(named).collect())
    }

    /// Checks that scene `text` would load, by [`load_scene`](Self::load_scene) into this world
    /// without its entities.
    ///
    /// Fails like `load_scene`, except for IDs the world has.
    #[doc(hidden)]
    pub fn scene_loads(&self, text: &str) -> gg_core::Result<()> {
        self.emptied().load_scene(text).map(drop)
    }

    /// Scene `text` in canonical form, so hand-written text compares with engine-saved.
    ///
    /// The text is loaded as [`scene_loads`](Self::scene_loads) checks, then saved again by
    /// [`save_scene`](Self::save_scene).
    ///
    /// Fails like `scene_loads` and `save_scene`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_canonical(&self, text: &str) -> Result<String> {
        let mut loaded = self.emptied();
        let roots = loaded.load_scene(text)?;
        loaded.save_scene(&roots)
    }

    /// Scene `text`, which loaded before the file of an asset it names by path moved, in canonical
    /// form with the names that assets have now.
    ///
    /// `None` where no asset's file moved, or the text doesn't load by the paths from before either.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_renamed(&self, text: &str) -> Option<String> {
        let mut loaded = self.emptied();
        loaded.assets = std::sync::Arc::new(self.assets.with_lost_paths()?);
        let roots = loaded.load_scene(text).ok()?;
        loaded.assets = std::sync::Arc::clone(&self.assets);
        loaded.save_scene(&roots).ok()
    }

    /// The world's content as text, a line per field, in the order
    /// [`difference`](Self::difference) walks them.
    ///
    /// A line holds the entity ID, then the component and field path as an error names them
    /// (`Sprite.color.x`), then the value as a recording writes it, every NaN as one. An entity
    /// without components gets only its ID. Diffing two machines' dumps of worlds that should
    /// match gives where they part.
    #[doc(hidden)]
    pub fn dump(&self) -> String {
        let _zone = gg_core::zone!();
        let mut ids: Vec<EntityId> = ids(self).collect();
        ids.sort_unstable();
        let mut out = String::new();
        for id in ids {
            let entity = self.entity(id).expect("a living entity's ID");
            let mut names: Vec<&str> = components(self, entity).collect();
            if names.is_empty() {
                out.push_str(&format!("{id}\n"));
            }
            names.sort_unstable();
            for name in names {
                let value = self.get_field(entity, name, "");
                let value = value.expect("a component reads whole");
                leaves(&mut out, self, &format!("{id} {name}"), &value);
            }
        }
        out
    }
}

/// What [`World::scene_edit`] finds: entities to create, until none is left, then the rest.
#[cfg(feature = "dev")]
#[derive(Debug, PartialEq)]
#[doc(hidden)]
pub enum SceneEdit {
    /// Creates of entities the scene holds and the world lacks, each parent before its children.
    /// Changes of instances' links come with them, and the moves and deletes those need.
    Creates(Vec<Operation>),
    /// The changes once every entity is there: adds, removes, sets, reparents, then deletes.
    Changes(Vec<Operation>),
}

/// The name of [`Parent`](super::Parent)'s type. Reparents change it, not sets.
#[cfg(feature = "dev")]
const PARENT: &str = "Parent";

/// The name of [`PrefabRoot`](crate::PrefabRoot)'s type. It is changed before the rest, because the
/// instance's prefab entities come with it.
#[cfg(feature = "dev")]
const LINK: &str = "PrefabRoot";

/// The IDs of the entities `world`'s instances give, per [`World::claims`].
///
/// Fails if an instance's template does.
#[cfg(feature = "dev")]
fn given(world: &World) -> Result<HashSet<EntityId>> {
    let tops = world.query::<Entity>();
    let tops = tops.filter(|&entity| world.parent(entity).is_ok_and(|up| up.is_none()));
    let tops: Vec<Entity> = tops.collect();
    let claims = world.claims(&tops, &mut Expanding::default())?;
    let given = claims
        .instances
        .iter()
        .flat_map(|(_, instance)| &instance.ids[1..]);
    Ok(given.copied().collect())
}

/// The IDs of `world`'s entities, in no order.
fn ids(world: &World) -> impl Iterator<Item = EntityId> + '_ {
    let ids = world.query::<Entity>().map(|entity| world.id(entity));
    ids.map(|id| id.expect("a living entity has an ID"))
}

/// The IDs of `world`'s entities a scene names, in no order. That is all but models' nodes,
/// because the world spawns those with their roots.
#[cfg(feature = "dev")]
fn scene_ids(world: &World) -> impl Iterator<Item = EntityId> + '_ {
    let entities = world.query::<Entity>();
    let named = entities.filter(|&entity| world.get::<ModelNode>(entity).is_none());
    named.map(|entity| world.id(entity).expect("a living entity has an ID"))
}

/// Like [`first`], but every path under `path` where `a` and `b` differ, with `b`'s value.
#[cfg(feature = "dev")]
fn changes(
    a: &Value,
    ours: &World,
    b: &Value,
    theirs: &World,
    path: String,
    out: &mut Vec<(String, Value)>,
) {
    let floats = |a: &[f32], b: &[f32], out: &mut Vec<(String, Value)>| {
        let parts = reflect::COMPONENTS.into_iter().zip(a.iter().zip(b));
        for (name, (&x, &y)) in parts {
            if !same_f32(x, y) {
                out.push((reflect::join(&path, name), Value::F32(y)));
            }
        }
    };
    let float64s = |a: &[f64], b: &[f64], out: &mut Vec<(String, Value)>| {
        let parts = reflect::COMPONENTS.into_iter().zip(a.iter().zip(b));
        for (name, (&x, &y)) in parts {
            if !same_f64(x, y) {
                out.push((reflect::join(&path, name), Value::F64(y)));
            }
        }
    };
    match (a, b) {
        (Value::Struct(x), Value::Struct(y)) if same_names(x, y) => {
            for ((name, x), (_, y)) in x.iter().zip(y) {
                changes(x, ours, y, theirs, reflect::join(&path, name), out);
            }
        }
        (Value::List(x), Value::List(y)) if x.len() == y.len() => {
            for (i, (x, y)) in x.iter().zip(y).enumerate() {
                changes(x, ours, y, theirs, format!("{path}[{i}]"), out);
            }
        }
        (Value::Vec2(x), Value::Vec2(y)) => floats(x.as_ref(), y.as_ref(), out),
        (Value::Vec3(x), Value::Vec3(y)) => floats(x.as_ref(), y.as_ref(), out),
        (Value::Vec4(x), Value::Vec4(y)) => floats(x.as_ref(), y.as_ref(), out),
        (Value::DVec3(x), Value::DVec3(y)) => float64s(x.as_ref(), y.as_ref(), out),
        _ => {
            if !same(a, ours, b, theirs) {
                out.push((path, b.clone()));
            }
        }
    }
}

/// `value` of world `from`, with each entity it holds replaced by the one of the same ID in `to`.
/// Where `to` has none, the entity is a dead one, like a game's reference to a deleted entity.
#[cfg(feature = "dev")]
fn rehome(value: &Value, from: &World, to: &World) -> Value {
    let fields = |fields: &[(reflect::Ident, Value)]| {
        let fields = fields
            .iter()
            .map(|(name, value)| (name.clone(), rehome(value, from, to)));
        fields.collect()
    };
    match value {
        &Value::Entity(entity) => {
            let id = from.id(entity).expect("a scene's entities are alive");
            Value::Entity(to.entity(id).unwrap_or(Entity::DEAD))
        }
        Value::Option(Some(value)) => Value::Option(Some(Box::new(rehome(value, from, to)))),
        Value::List(items) => {
            Value::List(items.iter().map(|item| rehome(item, from, to)).collect())
        }
        Value::Struct(given) => Value::Struct(fields(given)),
        Value::Variant(name, given) => Value::Variant(name.clone(), fields(given)),
        other => other.clone(),
    }
}

fn components(world: &World, entity: Entity) -> impl Iterator<Item = &str> {
    world.components_of(entity).expect("the entity is alive")
}

/// Where entity `id` first differs between `ours` and `theirs`. At least one world has it.
fn differs(id: EntityId, ours: &World, theirs: &World) -> Option<Difference> {
    let at = |component: Option<&str>, path: String, ours, theirs| {
        let component = component.map(str::to_owned);
        Some(Difference {
            entity: id,
            component,
            path,
            ours,
            theirs,
        })
    };
    let (Some(a), Some(b)) = (ours.entity(id), theirs.entity(id)) else {
        return at(None, String::new(), None, None);
    };
    let mut names: Vec<&str> = components(ours, a).chain(components(theirs, b)).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        match (ours.get_field(a, name, ""), theirs.get_field(b, name, "")) {
            (Ok(x), Ok(y)) => {
                if let Some((path, x, y)) = first(&x, ours, &y, theirs, String::new()) {
                    return at(Some(name), path, Some(x), Some(y));
                }
            }
            (x, y) => return at(Some(name), String::new(), x.ok(), y.ok()),
        }
    }
    None
}

/// The first path under `path` where `a` (in `ours`) and `b` (in `theirs`) differ, with their
/// values.
fn first(
    a: &Value,
    ours: &World,
    b: &Value,
    theirs: &World,
    path: String,
) -> Option<(String, Value, Value)> {
    let floats = |a: &[f32], b: &[f32]| {
        let mut parts = reflect::COMPONENTS.into_iter().zip(a.iter().zip(b));
        let (name, (&x, &y)) = parts.find(|(_, (x, y))| !same_f32(**x, **y))?;
        Some((reflect::join(&path, name), Value::F32(x), Value::F32(y)))
    };
    let float64s = |a: &[f64], b: &[f64]| {
        let mut parts = reflect::COMPONENTS.into_iter().zip(a.iter().zip(b));
        let (name, (&x, &y)) = parts.find(|(_, (x, y))| !same_f64(**x, **y))?;
        Some((reflect::join(&path, name), Value::F64(x), Value::F64(y)))
    };
    match (a, b) {
        (Value::Struct(x), Value::Struct(y)) if same_names(x, y) => {
            let mut fields = x.iter().zip(y);
            fields.find_map(|((name, x), (_, y))| {
                first(x, ours, y, theirs, reflect::join(&path, name))
            })
        }
        (Value::List(x), Value::List(y)) if x.len() == y.len() => {
            let mut items = x.iter().zip(y).enumerate();
            items.find_map(|(i, (x, y))| first(x, ours, y, theirs, format!("{path}[{i}]")))
        }
        (Value::Vec2(x), Value::Vec2(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::Vec3(x), Value::Vec3(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::Vec4(x), Value::Vec4(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::DVec3(x), Value::DVec3(y)) => float64s(x.as_ref(), y.as_ref()),
        _ => (!same(a, ours, b, theirs)).then(|| (path, a.clone(), b.clone())),
    }
}

/// Whether `a` (in `ours`) and `b` (in `theirs`) are the same, like the hash tells values apart.
pub(super) fn same(a: &Value, ours: &World, b: &Value, theirs: &World) -> bool {
    let floats = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(&x, &y)| same_f32(x, y));
    let fields = |x: &[(reflect::Ident, Value)], y: &[(reflect::Ident, Value)]| {
        let mut both = x.iter().zip(y);
        same_names(x, y) && both.all(|((_, x), (_, y))| same(x, ours, y, theirs))
    };
    match (a, b) {
        (&Value::F32(x), &Value::F32(y)) => same_f32(x, y),
        (&Value::F64(x), &Value::F64(y)) => same_f64(x, y),
        (Value::Vec2(x), Value::Vec2(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::Vec3(x), Value::Vec3(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::Vec4(x), Value::Vec4(y)) => floats(x.as_ref(), y.as_ref()),
        (Value::DVec3(x), Value::DVec3(y)) => x
            .to_array()
            .into_iter()
            .zip(y.to_array())
            .all(|(x, y)| same_f64(x, y)),
        (Value::Quat(x), Value::Quat(y)) => floats(&x.to_array(), &y.to_array()),
        (&Value::Entity(x), &Value::Entity(y)) => ours.id(x) == theirs.id(y),
        (&Value::Texture(x), &Value::Texture(y)) => {
            ours.assets().name(x) == theirs.assets().name(y)
        }
        (&Value::Model(x), &Value::Model(y)) => {
            ours.assets().model_name(x) == theirs.assets().model_name(y)
        }
        (&Value::Font(x), &Value::Font(y)) => {
            ours.assets().font_name(x) == theirs.assets().font_name(y)
        }
        (&Value::Prefab(x), &Value::Prefab(y)) => {
            ours.assets().prefab_name(x) == theirs.assets().prefab_name(y)
        }
        (Value::Option(x), Value::Option(y)) => match (x, y) {
            (Some(x), Some(y)) => same(x, ours, y, theirs),
            (x, y) => x.is_none() && y.is_none(),
        },
        (Value::List(x), Value::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same(x, ours, y, theirs))
        }
        (Value::Struct(x), Value::Struct(y)) => fields(x, y),
        (Value::Variant(m, x), Value::Variant(n, y)) => m == n && fields(x, y),
        // Booleans, integers, strings, what's opaque, and values of other kinds.
        _ => a == b,
    }
}

/// Compares by bits, like the hash: every NaN as one, -0.0 apart from 0.0.
fn same_f32(x: f32, y: f32) -> bool {
    x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan()
}

/// Compares like [`same_f32`].
fn same_f64(x: f64, y: f64) -> bool {
    x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan()
}

/// Whether two structs' or variants' fields have the same names, in order.
fn same_names(x: &[(reflect::Ident, Value)], y: &[(reflect::Ident, Value)]) -> bool {
    x.len() == y.len() && x.iter().zip(y).all(|((m, _), (n, _))| m == n)
}

/// Writes a line per field of `value` at `at`, for [`World::dump`].
fn leaves(out: &mut String, world: &World, at: &str, value: &Value) {
    let floats = |out: &mut String, xs: &[f32]| {
        for (name, &x) in reflect::COMPONENTS.into_iter().zip(xs) {
            leaves(out, world, &reflect::join(at, name), &Value::F32(x));
        }
    };
    let float64s = |out: &mut String, xs: &[f64]| {
        for (name, &x) in reflect::COMPONENTS.into_iter().zip(xs) {
            leaves(out, world, &reflect::join(at, name), &Value::F64(x));
        }
    };
    match value {
        Value::Struct(fields) if !fields.is_empty() => {
            for (name, value) in fields {
                leaves(out, world, &reflect::join(at, name), value);
            }
        }
        Value::List(items) if !items.is_empty() => {
            for (i, item) in items.iter().enumerate() {
                leaves(out, world, &format!("{at}[{i}]"), item);
            }
        }
        Value::Vec2(v) => floats(out, v.as_ref()),
        Value::Vec3(v) => floats(out, v.as_ref()),
        Value::Vec4(v) => floats(out, v.as_ref()),
        Value::DVec3(v) => float64s(out, v.as_ref()),
        _ => {
            out.push_str(at);
            out.push(' ');
            text::write_folded(out, value, world);
            out.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "dev")]
    use gg_core::math::DVec3;
    #[cfg(feature = "dev")]
    use gg_core::math::Quat;
    use gg_core::math::Vec2;

    use super::*;
    use crate::Transform;
    use crate::reflect::fixtures::{Everything, everything};

    #[derive(Clone, Copy, crate::Component)]
    struct Count(u32);

    /// Two worlds of the same entities by ID, the second loaded from the first's scene into other
    /// slots. One entity holds another, and the held one is a third's child.
    fn twins() -> (World, World, [Entity; 3]) {
        let mut world = World::seeded(5);
        let child = world.spawn(Transform::IDENTITY);
        let holder = world.spawn(Everything {
            target: Some(child),
            ..everything()
        });
        let parent = world.spawn(Transform::IDENTITY);
        world.set_parent(child, Some(parent)).expect("no cycle");
        let text = world.save_scene(&[holder, parent]).expect("saved");
        let mut other = World::seeded(6);
        other.register::<Transform>().expect("registered");
        other.register::<Everything>().expect("registered");
        let spare: Vec<Entity> = (0..3).map(|_| other.spawn(())).collect();
        for entity in spare {
            other.despawn(entity).expect("alive");
        }
        other.load_scene(&text).expect("loaded");
        (world, other, [holder, child, parent])
    }

    fn twin(world: &World, other: &World, entity: Entity) -> Entity {
        other
            .entity(world.id(entity).expect("alive"))
            .expect("loaded")
    }

    #[test]
    fn the_same_entities_in_other_slots_are_the_same() {
        let (world, other, [holder, ..]) = twins();
        assert_ne!(holder, twin(&world, &other, holder), "in another slot");
        assert_eq!(world.hash().content, other.hash().content);
        assert_eq!(world.difference(&other), None);
        assert_eq!(world.dump(), other.dump());
    }

    #[test]
    fn the_first_difference_names_its_entity_component_and_field() {
        let (mut world, other, [holder, ..]) = twins();
        let mut set = |path, value| {
            let set = world.set_field(holder, "Everything", path, &value);
            set.expect("set");
        };
        set("rect[1].y", Value::F32(2.0));
        // A later field, which comes second.
        set("pair.1", Value::Int(9));
        let id = world.id(holder).expect("alive");
        let expected = Difference {
            entity: id,
            component: Some("Everything".to_owned()),
            path: "rect[1].y".to_owned(),
            ours: Some(Value::F32(2.0)),
            theirs: Some(Value::F32(1.0)),
        };
        assert_eq!(world.difference(&other), Some(expected));
        // Their dumps differ only in those fields' lines.
        let (ours, theirs) = (world.dump(), other.dump());
        assert_eq!(ours.lines().count(), theirs.lines().count());
        let lines = ours.lines().zip(theirs.lines());
        let differ: Vec<(String, String)> = lines
            .filter(|(a, b)| a != b)
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect();
        let line = |path: &str, value: &str| format!("{id} Everything.{path} {value}");
        let expected = [
            (line("rect[1].y", "F32(2.0)"), line("rect[1].y", "F32(1.0)")),
            (line("pair.1", "Int(9)"), line("pair.1", "Int(-4)")),
        ];
        assert_eq!(differ, expected);
    }

    #[test]
    fn floats_differ_as_the_hash_tells_them_apart() {
        let (mut world, mut other, [holder, ..]) = twins();
        let theirs = twin(&world, &other, holder);
        let angle = |world: &mut World, entity, bits: u32| {
            let all = world.get_mut::<Everything>(entity).expect("everything");
            all.angle = f32::from_bits(bits);
        };
        // NaNs of other signs and payloads are one.
        angle(&mut world, holder, 0x7fc0_0000);
        angle(&mut other, theirs, 0xffc1_2345);
        assert_eq!(world.difference(&other), None);
        assert_eq!(world.dump(), other.dump());
        // -0.0 isn't 0.0.
        angle(&mut world, holder, 0.0f32.to_bits());
        angle(&mut other, theirs, (-0.0f32).to_bits());
        let difference = world.difference(&other).expect("a difference");
        assert_eq!(difference.path, "angle");
        let (Some(Value::F32(x)), Some(Value::F32(y))) = (difference.ours, difference.theirs)
        else {
            panic!("two floats");
        };
        assert_eq!(
            (x.to_bits(), y.to_bits()),
            (0.0f32.to_bits(), (-0.0f32).to_bits())
        );
        // A vector's component, by its name.
        angle(&mut world, holder, (-0.0f32).to_bits());
        let all = world.get_mut::<Everything>(holder).expect("everything");
        all.rect[0] = Vec2::new(0.0, -0.0);
        let difference = world.difference(&other).expect("a difference");
        assert_eq!(difference.path, "rect[0].y");
    }

    #[test]
    fn an_entity_held_is_the_same_by_its_id_in_each_world() {
        let (mut world, other, [holder, child, parent]) = twins();
        let target = |entity| Value::Option(Some(Box::new(Value::Entity(entity))));
        let set = world.set_field(holder, "Everything", "target", &target(parent));
        set.expect("set");
        let difference = world.difference(&other).expect("a difference");
        assert_eq!(difference.path, "target");
        let held = |value: Option<Value>, world: &World| match value {
            Some(Value::Option(Some(held))) => match *held {
                Value::Entity(entity) => world.id(entity),
                _ => None,
            },
            _ => None,
        };
        assert_eq!(held(difference.ours, &world), world.id(parent));
        assert_eq!(held(difference.theirs, &other), world.id(child));
    }

    #[test]
    fn an_entity_or_a_component_in_one_world_alone_differs() {
        let (mut world, other, [_, child, _]) = twins();
        world.insert(child, Count(1)).expect("alive");
        let difference = world.difference(&other).expect("a difference");
        assert_eq!(difference.component.as_deref(), Some("Count"));
        assert_eq!((difference.path.as_str(), &difference.theirs), ("", &None));
        assert!(difference.ours.is_some());
        world.remove::<Count>(child).expect("alive");
        assert_eq!(world.difference(&other), None);
        // An entity without components differs, though the content hash leaves it out.
        let spawned = world.spawn(());
        let expected = Difference {
            entity: world.id(spawned).expect("alive"),
            component: None,
            path: String::new(),
            ours: None,
            theirs: None,
        };
        assert_eq!(other.difference(&world), Some(expected.clone()));
        let alone = expected.entity.to_string();
        assert!(world.dump().lines().any(|line| line == alone));
    }

    #[test]
    fn entities_are_walked_by_their_ids_not_their_tables() {
        let mut world = World::seeded(8);
        let entities: Vec<Entity> = (0..8).map(|i| world.spawn(Count(i))).collect();
        let other = world.clone();
        for &entity in &entities {
            world.get_mut::<Count>(entity).expect("alive").0 += 100;
        }
        let lowest = entities.iter().min_by_key(|&&entity| world.id(entity));
        let lowest = *lowest.expect("entities");
        assert_ne!(lowest, entities[0], "the lowest ID isn't the first row");
        let difference = world.difference(&other).expect("a difference");
        assert_eq!(Some(difference.entity), world.id(lowest));
        assert_eq!(difference.path, "0");
    }

    /// A scene edit keeps what the world changed that the file doesn't, and leaves alone what the
    /// world deleted.
    ///
    /// The edit makes new entities first, then sets, an add, a remove, a reparent and a delete.
    /// One undo reverses them all. Asked again, the edit finds nothing left, and names the deleted
    /// entity it left out.
    #[cfg(feature = "dev")]
    #[test]
    fn a_scene_edit_takes_the_world_from_the_files_old_text_to_its_new() {
        // The file, as a world of its own.
        let mut file = World::seeded(10);
        let a = file.spawn((Transform::IDENTITY, Count(1)));
        let b = file.spawn(Transform::IDENTITY);
        let c = file.spawn(Transform::IDENTITY);
        let d = file.spawn(Count(4));
        file.set_parent(b, Some(a)).expect("no cycle");
        let old = file.save_scene(&[a, c, d]).expect("saved");
        // The game's world, loaded from the file. The game turns a, takes c away and gives d a
        // transform.
        let mut world = World::seeded(11);
        world.register::<Transform>().expect("registered");
        world.register::<Everything>().expect("registered");
        world.register::<Count>().expect("registered");
        world.load_scene(&old).expect("loaded");
        let [a_id, b_id, c_id, d_id] = [a, b, c, d].map(|entity| file.id(entity).expect("alive"));
        let here = |world: &World, id| world.entity(id).expect("alive");
        let turned = Transform {
            rotation: Quat::from_rotation_z(1.0),
            ..Transform::IDENTITY
        };
        world.insert(here(&world, a_id), turned).expect("alive");
        world.despawn(here(&world, c_id)).expect("alive");
        world
            .insert(here(&world, d_id), Transform::IDENTITY)
            .expect("alive");
        // The file saved again: a moved and counted on, b gone, c moved, d under a without its
        // count. It also has two more entities: e holding a, and e's child f holding e.
        let moved = |x| Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            ..Transform::IDENTITY
        };
        file.insert(a, moved(2.0)).expect("alive");
        file.insert(a, Count(7)).expect("alive");
        file.despawn(b).expect("alive");
        file.insert(c, moved(3.0)).expect("alive");
        file.set_parent(d, Some(a)).expect("no cycle");
        file.remove::<Count>(d).expect("alive");
        let e = file.spawn(Everything {
            target: Some(a),
            ..everything()
        });
        let f = file.spawn(everything());
        file.set_parent(f, Some(e)).expect("no cycle");
        file.get_mut::<Everything>(f).expect("everything").target = Some(e);
        let new = file.save_scene(&[a, c, e]).expect("saved");
        let [e_id, f_id] = [e, f].map(|entity| file.id(entity).expect("alive"));
        let before = world.dump();
        let mut log = crate::ecs::Log::default();
        let SceneEdit::Creates(creates) = world.scene_edit(Some(&old), &new).expect("an edit")
        else {
            panic!("the new entities first");
        };
        let made: Vec<Option<EntityId>> = creates.iter().map(Operation::entity).collect();
        assert_eq!(made, [Some(e_id), Some(f_id)], "each parent first");
        log.apply_all(&mut world, creates).expect("created");
        let SceneEdit::Changes(rest) = world.scene_edit(Some(&old), &new).expect("an edit") else {
            panic!("every entity is made");
        };
        log.append(&mut world, rest).expect("applied");
        let transform = |world: &World, id| *world.get::<Transform>(here(world, id)).expect("one");
        assert_eq!(
            transform(&world, a_id),
            Transform {
                rotation: turned.rotation,
                ..moved(2.0)
            },
            "moved, and still turned"
        );
        assert_eq!(world.get::<Count>(here(&world, a_id)).map(|n| n.0), Some(7));
        assert!(world.entity(b_id).is_none(), "deleted");
        assert!(world.entity(c_id).is_none(), "left alone");
        let d_here = here(&world, d_id);
        assert_eq!(
            world.parent(d_here).expect("alive"),
            Some(here(&world, a_id))
        );
        assert!(world.get::<Count>(d_here).is_none(), "removed");
        assert!(world.get::<Transform>(d_here).is_some(), "the game's, kept");
        let held = |world: &World, id| {
            world
                .get::<Everything>(here(world, id))
                .expect("one")
                .target
        };
        assert_eq!(held(&world, e_id), Some(here(&world, a_id)));
        assert_eq!(
            held(&world, f_id),
            Some(here(&world, e_id)),
            "a new one holds a new one"
        );
        assert_eq!(
            world.parent(here(&world, f_id)).expect("alive"),
            Some(here(&world, e_id))
        );
        assert_eq!(
            world.scene_edit(Some(&old), &new).expect("an edit"),
            SceneEdit::Changes(Vec::new()),
            "nothing left"
        );
        assert_eq!(
            world.scene_left_out(&old, &[], &new).expect("both load"),
            [(c_id, None)],
            "c, which the game deleted and the file moved; not b, which the file deleted"
        );
        assert_eq!(log.edits().len(), 1, "one edit");
        assert!(log.undo(&mut world).expect("undone"));
        assert_eq!(world.dump(), before);
        // Without what the file held, the world stands for it. The file's values win where the
        // world's differ, and nothing is removed or deleted.
        let SceneEdit::Creates(creates) = world.scene_edit(None, &new).expect("an edit") else {
            panic!("the new entities first");
        };
        log.apply_all(&mut world, creates).expect("created");
        let SceneEdit::Changes(rest) = world.scene_edit(None, &new).expect("an edit") else {
            panic!("every entity is made");
        };
        log.append(&mut world, rest).expect("applied");
        assert_eq!(
            transform(&world, a_id),
            moved(2.0),
            "the file's, turn and all"
        );
        assert!(world.entity(b_id).is_some(), "not deleted");
        assert!(
            world.get::<Count>(here(&world, d_id)).is_some(),
            "not removed"
        );
        log.clear(&mut world);
    }

    /// A save turning a chain upside down, each child made its parent's parent, applies at any
    /// entity IDs. Entities go parents first, as the new text has them.
    #[cfg(feature = "dev")]
    #[test]
    fn a_scene_edit_turns_a_hierarchy_upside_down() {
        for seed in 0..8 {
            let mut file = World::seeded(seed);
            let [a, b, c] = [(); 3].map(|()| file.spawn(Transform::IDENTITY));
            file.set_parent(b, Some(a)).expect("no cycle");
            file.set_parent(c, Some(b)).expect("no cycle");
            let old = file.save_scene(&[a]).expect("saved");
            let mut world = World::seeded(seed + 100);
            world.register::<Transform>().expect("registered");
            world.load_scene(&old).expect("loaded");
            file.set_parent(c, None).expect("no cycle");
            file.set_parent(b, Some(c)).expect("no cycle");
            file.set_parent(a, Some(b)).expect("no cycle");
            let new = file.save_scene(&[c]).expect("saved");
            let SceneEdit::Changes(moves) = world.scene_edit(Some(&old), &new).expect("an edit")
            else {
                panic!("nothing to make");
            };
            let mut log = crate::ecs::Log::default();
            log.append(&mut world, moves).expect("applied");
            let ids = [a, b, c].map(|entity| file.id(entity).expect("alive"));
            let parent = |id| {
                let entity = world.entity(id).expect("alive");
                world
                    .parent(entity)
                    .expect("alive")
                    .and_then(|up| world.id(up))
            };
            assert_eq!(
                ids.map(parent),
                [Some(ids[1]), Some(ids[2]), None],
                "seed {seed}"
            );
        }
    }

    /// A scene edit keeps an entity the file holds that the game moved under one the file drops.
    ///
    /// It goes back to the file's parent, or to the nearest the world still has.
    #[cfg(feature = "dev")]
    #[test]
    fn a_scene_edit_keeps_what_the_game_moved_under_an_entity_the_file_drops() {
        let mut file = World::seeded(14);
        let [top, parent, kept, other, dropped] = [(); 5].map(|()| file.spawn(Transform::IDENTITY));
        file.set_parent(parent, Some(top)).expect("no cycle");
        file.set_parent(kept, Some(parent)).expect("no cycle");
        file.set_parent(other, Some(top)).expect("no cycle");
        let old = file.save_scene(&[top, dropped]).expect("saved");
        let new = file.save_scene(&[top]).expect("saved");
        let mut world = World::seeded(15);
        world.register::<Transform>().expect("registered");
        world.load_scene(&old).expect("loaded");
        let ids = [top, parent, kept, other, dropped].map(|entity| file.id(entity).expect("alive"));
        let [_, parent, kept, other, dropped] = ids.map(|id| world.entity(id).expect("alive"));
        for moved in [kept, other] {
            world.set_parent(moved, Some(dropped)).expect("no cycle");
        }
        world.despawn(parent).expect("alive");
        let SceneEdit::Changes(changes) = world.scene_edit(Some(&old), &new).expect("an edit")
        else {
            panic!("nothing to make");
        };
        let mut log = crate::ecs::Log::default();
        log.apply_all(&mut world, changes).expect("applied");
        assert!(world.entity(ids[4]).is_none(), "dropped");
        for id in [ids[2], ids[3]] {
            let entity = world.entity(id).expect("the file holds it");
            assert_eq!(world.parent(entity).expect("alive"), world.entity(ids[0]));
        }
    }

    /// A scene edit leaves alone a component the game took away that the file doesn't change.
    ///
    /// It also leaves alone what goes under an entity the game deleted, and names it. It deletes
    /// what the file no longer holds under an entity it moves out from under another it deletes.
    #[cfg(feature = "dev")]
    #[test]
    fn a_scene_edit_leaves_alone_what_the_game_took_away() {
        let mut file = World::seeded(12);
        let [g1, k, g2] = [(); 3].map(|()| file.spawn(Transform::IDENTITY));
        file.set_parent(k, Some(g1)).expect("no cycle");
        file.set_parent(g2, Some(k)).expect("no cycle");
        let x = file.spawn((Transform::IDENTITY, Count(3)));
        let p = file.spawn(Transform::IDENTITY);
        let old = file.save_scene(&[g1, x, p]).expect("saved");
        let mut world = World::seeded(13);
        world.register::<Transform>().expect("registered");
        world.register::<Count>().expect("registered");
        world.register::<crate::Name>().expect("registered");
        world.load_scene(&old).expect("loaded");
        let [g1_id, k_id, g2_id, x_id, p_id] =
            [g1, k, g2, x, p].map(|entity| file.id(entity).expect("alive"));
        let here = |world: &World, id| world.entity(id).expect("alive");
        // The game takes x's count away, and deletes p.
        world.remove::<Count>(here(&world, x_id)).expect("alive");
        world.despawn(here(&world, p_id)).expect("alive");
        // The file keeps only k of its chain, as a root, moves x, and puts a child under p.
        file.set_parent(k, None).expect("no cycle");
        file.set_parent(g2, Some(g1)).expect("no cycle");
        file.despawn(g1).expect("alive");
        file.insert(
            x,
            Transform {
                translation: DVec3::X,
                ..Transform::IDENTITY
            },
        )
        .expect("alive");
        let n = file.spawn((Transform::IDENTITY, crate::Name("Kid".to_owned())));
        file.set_parent(n, Some(p)).expect("no cycle");
        let new = file.save_scene(&[k, x, p]).expect("saved");
        let SceneEdit::Changes(changes) = world.scene_edit(Some(&old), &new).expect("an edit")
        else {
            panic!("nothing to make: n's parent is gone");
        };
        crate::ecs::Log::default()
            .apply_all(&mut world, changes)
            .expect("applied");
        assert!(
            world.entity(g1_id).is_none() && world.entity(g2_id).is_none(),
            "both deleted"
        );
        assert_eq!(world.parent(here(&world, k_id)).expect("alive"), None);
        let x_here = here(&world, x_id);
        assert!(world.get::<Count>(x_here).is_none(), "still taken away");
        assert_eq!(
            world.get::<Transform>(x_here).map(|at| at.translation.x),
            Some(1.0)
        );
        let n_id = file.id(n).expect("alive");
        assert!(world.entity(n_id).is_none(), "its parent is gone");
        // Not p, because the file doesn't change p.
        assert_eq!(
            world.scene_left_out(&old, &[], &new).expect("both load"),
            [(n_id, Some("Kid".to_owned()))],
            "n, under p, which the game deleted, by the name the file gives"
        );
    }

    #[test]
    fn a_layout_alone_is_no_difference() {
        let mut world = World::seeded(9);
        let entities: Vec<Entity> = (0..4).map(|i| world.spawn(Count(i))).collect();
        let other = world.clone();
        // Moves to the end of its table, through another table.
        world
            .insert(entities[0], Transform::IDENTITY)
            .expect("alive");
        world.remove::<Transform>(entities[0]).expect("alive");
        assert_ne!(world.hash().layout, other.hash().layout);
        assert_eq!(world.difference(&other), None);
        assert_eq!(world.dump(), other.dump());
    }

    #[cfg(feature = "dev")]
    #[test]
    fn a_relink_keeps_what_no_link_gives_under_the_ids_it_was_under() {
        use crate::models::{Nodes, Part};
        use crate::{ModelRoot, PrefabRoot, WorldInternal};
        use std::sync::Arc;

        let mut world = World::seeded(21);
        world.register::<Transform>().expect("registered");
        world.register::<Count>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<ModelRoot>().expect("registered");
        world.register::<ModelNode>().expect("registered");

        // A model with one node so we verify ModelNode children are not reparented.
        let model = world.assets_mut().add_model(
            "models/prop.glb".into(),
            "models/prop.glb".into(),
            Nodes {
                parts: vec![Part {
                    name: Some(Arc::from("mesh")),
                    transform: Transform::IDENTITY,
                    parent: None,
                    primitive: None,
                    light: None,
                    skin: None,
                }],
                ..Nodes::default()
            },
        );

        // Prefab with root -> h1 -> h2 (3 entities: root + 2 linked descendants).
        let prefab_text = "\
(entities: {
    \"0000000000000001\": (Transform: ()),
    \"0000000000000002\": (Parent: (\"0000000000000001\"), Transform: ()),
    \"0000000000000003\": (Parent: (\"0000000000000002\"), Transform: ()),
})\n";
        let prefab = world.assets_mut().add_prefab(
            "prefabs/rig.prefab".into(),
            "prefabs/rig.prefab".into(),
            Some(prefab_text.into()),
        );

        // Build `after` (the file with the prefab linked) and get its mixed child IDs.
        let mut file = World::seeded(22);
        file.register::<Transform>().expect("registered");
        file.register::<Count>().expect("registered");
        file.register::<PrefabRoot>().expect("registered");
        file.register::<ModelRoot>().expect("registered");
        file.register::<ModelNode>().expect("registered");
        let _ = file.assets_mut().add_model(
            "models/prop.glb".into(),
            "models/prop.glb".into(),
            Nodes {
                parts: vec![Part {
                    name: Some(Arc::from("mesh")),
                    transform: Transform::IDENTITY,
                    parent: None,
                    primitive: None,
                    light: None,
                    skin: None,
                }],
                ..Nodes::default()
            },
        );
        let file_prefab = file.assets_mut().add_prefab(
            "prefabs/rig.prefab".into(),
            "prefabs/rig.prefab".into(),
            Some(prefab_text.into()),
        );
        let file_root = file.spawn(Transform::IDENTITY);
        let root_id = file.id(file_root).expect("alive");
        let mut log_file = crate::ecs::Log::default();
        log_file
            .apply_all(
                &mut file,
                vec![Operation::Add {
                    entity: root_id,
                    component: "PrefabRoot".into(),
                    value: Value::Struct(vec![("0".into(), Value::Prefab(file_prefab))]),
                }],
            )
            .expect("link in file");
        let new_scene = file.save_scene(&[file_root]).expect("saved");

        let mut expanding = Expanding::default();
        let inst = file
            .instance(file_root, &mut expanding)
            .expect("instance")
            .expect("linked");
        let [_, h1_id, h2_id] = [inst.ids[0], inst.ids[1], inst.ids[2]];

        // Case 1: Interleaved `root -> h1 -> c -> h2 -> d`, plus a ModelRoot on `h1` (with a
        // ModelNode child that must NOT be reparented). All entities are unlinked in `world`.
        let root = world.spawn_as(Some(root_id), Transform::IDENTITY);
        let h1 = world.spawn_as(Some(h1_id), Transform::IDENTITY);
        world.put(h1, ModelRoot(model)).expect("model root");
        world.fit_nodes(h1, None);
        world.set_parent(h1, Some(root)).expect("parent");
        let c = world.spawn((Transform::IDENTITY, Count(10)));
        let c_id = world.id(c).expect("alive");
        world.set_parent(c, Some(h1)).expect("parent");
        let h2 = world.spawn_as(Some(h2_id), Transform::IDENTITY);
        world.set_parent(h2, Some(c)).expect("parent");
        let d = world.spawn((Transform::IDENTITY, Count(20)));
        let d_id = world.id(d).expect("alive");
        world.set_parent(d, Some(h2)).expect("parent");

        let SceneEdit::Creates(ops) = world.scene_edit(None, &new_scene).expect("scene edit")
        else {
            panic!("expected Creates pass for relink");
        };
        let mut log = crate::ecs::Log::default();
        log.apply_all(&mut world, ops)
            .expect("relink applies cleanly");
        assert!(world.entity(root_id).is_some());
        assert!(world.entity(h1_id).is_some(), "re-spawned by prefab");
        assert!(world.entity(h2_id).is_some(), "re-spawned by prefab");
        let c_now = world.entity(c_id).expect("c survived relink");
        let d_now = world.entity(d_id).expect("d survived relink");
        assert_eq!(world.get::<Count>(c_now).map(|c| c.0), Some(10));
        assert_eq!(world.get::<Count>(d_now).map(|c| c.0), Some(20));
        let under = |entity| world.parent(entity).expect("alive");
        assert_eq!(under(c_now), world.entity(h1_id), "back under its ID");
        assert_eq!(under(d_now), world.entity(h2_id), "back under its ID");

        // Case 2: Nested `root -> h1 -> h2 -> e`, and root-level held entity `h1 -> f` (when
        // unlinked and moved to root).
        let mut w2 = World::seeded(23);
        w2.register::<Transform>().expect("registered");
        w2.register::<Count>().expect("registered");
        w2.register::<PrefabRoot>().expect("registered");
        w2.register::<ModelRoot>().expect("registered");
        w2.register::<ModelNode>().expect("registered");
        let _ = w2.assets_mut().add_prefab(
            "prefabs/rig.prefab".into(),
            "prefabs/rig.prefab".into(),
            Some(prefab_text.into()),
        );
        let r2 = w2.spawn_as(Some(root_id), Transform::IDENTITY);
        let h1_2 = w2.spawn_as(Some(h1_id), Transform::IDENTITY);
        let h2_2 = w2.spawn_as(Some(h2_id), Transform::IDENTITY);
        // Put h1_2 as a root (no parent) and h2_2 under h1_2, with non-held `e` under h2_2.
        w2.set_parent(h2_2, Some(h1_2)).expect("parent");
        let e = w2.spawn((Transform::IDENTITY, Count(99)));
        let e_id = w2.id(e).expect("alive");
        w2.set_parent(e, Some(h2_2)).expect("parent");
        let _ = (r2, prefab);

        let SceneEdit::Creates(ops2) = w2.scene_edit(None, &new_scene).expect("scene edit 2")
        else {
            panic!("expected Creates pass 2");
        };
        crate::ecs::Log::default()
            .apply_all(&mut w2, ops2)
            .expect("nested root-held relink applies cleanly");
        let e_now = w2.entity(e_id).expect("e survived nested held delete");
        assert_eq!(w2.get::<Count>(e_now).map(|c| c.0), Some(99));
        assert_eq!(w2.parent(e_now).expect("alive"), w2.entity(h2_id));
    }

    #[cfg(feature = "dev")]
    #[test]
    fn relink_handles_held_and_non_held_descendants_under_model_nodes() {
        use std::sync::Arc;

        use crate::models::{Nodes, Part};
        use crate::{ModelRoot, PrefabRoot, WorldInternal};

        let make_model = |world: &mut World| {
            world.assets_mut().add_model(
                "models/rig.glb".into(),
                "models/rig.glb".into(),
                Nodes {
                    parts: vec![
                        Part {
                            name: Some(Arc::from("bone0")),
                            transform: Transform::IDENTITY,
                            parent: None,
                            primitive: None,
                            light: None,
                            skin: None,
                        },
                        Part {
                            name: Some(Arc::from("bone1")),
                            transform: Transform::IDENTITY,
                            parent: Some(0),
                            primitive: None,
                            light: None,
                            skin: None,
                        },
                    ],
                    ..Nodes::default()
                },
            )
        };
        let prefab_text = "\
(entities: {
    \"0000000000000001\": (Transform: ()),
    \"0000000000000002\": (Parent: (\"0000000000000001\"), Transform: ()),
    \"0000000000000003\": (Parent: (\"0000000000000002\"), Transform: ()),
})\n";
        let register_all = |world: &mut World| {
            world.register::<Transform>().expect("registered");
            world.register::<Count>().expect("registered");
            world.register::<PrefabRoot>().expect("registered");
            world.register::<ModelRoot>().expect("registered");
            world.register::<ModelNode>().expect("registered");
        };

        let mut file = World::seeded(31);
        register_all(&mut file);
        let _ = make_model(&mut file);
        let file_prefab = file.assets_mut().add_prefab(
            "prefabs/rig.prefab".into(),
            "prefabs/rig.prefab".into(),
            Some(prefab_text.into()),
        );
        let file_root = file.spawn(Transform::IDENTITY);
        let root_id = file.id(file_root).expect("alive");
        crate::ecs::Log::default()
            .apply_all(
                &mut file,
                vec![Operation::Add {
                    entity: root_id,
                    component: "PrefabRoot".into(),
                    value: Value::Struct(vec![("0".into(), Value::Prefab(file_prefab))]),
                }],
            )
            .expect("link in file");
        let new_scene = file.save_scene(&[file_root]).expect("saved");

        let mut expanding = Expanding::default();
        let inst = file
            .instance(file_root, &mut expanding)
            .expect("instance")
            .expect("linked");
        let (low_id, high_id) = if inst.ids[1] < inst.ids[2] {
            (inst.ids[1], inst.ids[2])
        } else {
            (inst.ids[2], inst.ids[1])
        };

        // Test BOTH `outer_held < inner_held` and `outer_held > inner_held`:
        // `root -> outer (held, ModelRoot) -> mn0 -> mn1 -> { inner (held) -> leaf_under_inner,
        // rescued_under_mn }`!
        for (outer_id, inner_id, attach_to_root) in [
            (low_id, high_id, true),
            (high_id, low_id, true),
            (low_id, high_id, false),
        ] {
            let mut world = World::seeded(32);
            register_all(&mut world);
            let model = make_model(&mut world);
            let _ = world.assets_mut().add_prefab(
                "prefabs/rig.prefab".into(),
                "prefabs/rig.prefab".into(),
                Some(prefab_text.into()),
            );
            let root = world.spawn_as(Some(root_id), Transform::IDENTITY);
            let outer = world.spawn_as(Some(outer_id), Transform::IDENTITY);
            world.put(outer, ModelRoot(model)).expect("model root");
            world.fit_nodes(outer, None);
            if attach_to_root {
                world.set_parent(outer, Some(root)).expect("parent");
            }
            let mn0 = world
                .children(outer)
                .expect("alive")
                .find(|&e| world.get::<ModelNode>(e).is_some())
                .expect("bone0 node");
            let mn1 = world
                .children(mn0)
                .expect("alive")
                .find(|&e| world.get::<ModelNode>(e).is_some())
                .expect("bone1 node");

            // Held entity nested two ModelNodes deep under `outer`.
            let inner = world.spawn_as(Some(inner_id), Transform::IDENTITY);
            world.set_parent(inner, Some(mn1)).expect("parent");

            // Non-held child under `inner` (ancestors are inner -> mn1 -> mn0 -> outer -> root/None).
            let leaf_under_inner = world.spawn((Transform::IDENTITY, Count(11)));
            let leaf_id = world.id(leaf_under_inner).expect("alive");
            world
                .set_parent(leaf_under_inner, Some(inner))
                .expect("parent");

            // Non-held child directly under ModelNode `mn1`.
            let rescued_under_mn = world.spawn((Transform::IDENTITY, Count(22)));
            let rescued_id = world.id(rescued_under_mn).expect("alive");
            world
                .set_parent(rescued_under_mn, Some(mn1))
                .expect("parent");

            let SceneEdit::Creates(ops) = world.scene_edit(None, &new_scene).expect("scene edit")
            else {
                panic!("expected Creates pass for relink");
            };
            crate::ecs::Log::default()
                .apply_all(&mut world, ops)
                .expect("relink with held/non-held under ModelNode applies cleanly");

            // Each goes back under its old parent's ID, or the ID of the model its node was of.
            let leaf_now = world.entity(leaf_id).expect("leaf_under_inner survived");
            assert_eq!(world.get::<Count>(leaf_now).map(|c| c.0), Some(11));
            let under = |entity| world.parent(entity).expect("alive");
            assert_eq!(under(leaf_now), world.entity(inner_id));

            let rescued_now = world.entity(rescued_id).expect("rescued_under_mn survived");
            assert_eq!(world.get::<Count>(rescued_now).map(|c| c.0), Some(22));
            assert_eq!(under(rescued_now), world.entity(outer_id));

            assert!(world.entity(outer_id).is_some(), "re-spawned by prefab");
            assert!(world.entity(inner_id).is_some(), "re-spawned by prefab");
        }
    }
}
