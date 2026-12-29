//! Prefabs' templates: what an instance spawns, and how each entity's ID in an instance mixes from
//! the instance's root's.
//!
//! A template is the prefab's text loaded into a world of its own, with its own instances'
//! entities, each field as the prefab has it.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError};

use gg_core::{Error, Result};

use super::read;
use crate::Prefab;
use crate::codes;
use crate::ecs::id::{self, EntityId};
use crate::ecs::table::{ComponentId, Row};
use crate::ecs::{Entity, Parent, World};

/// The most levels prefabs may nest through [`PrefabRoot`](crate::PrefabRoot) links.
const MAX_PREFAB_DEPTH: usize = 64;

/// A prefab's entities as its text loads them, which an instance takes.
///
/// The root comes first, then the rest in first-named order, then those of the instances in it.
pub(crate) struct Template {
    pub(crate) parts: Vec<Part>,
    /// Maximum parent-edge depth from the root (`0`) down to any part.
    pub(crate) max_depth: u32,
    /// What it was made from: its prefab's text, and that of each prefab in it.
    #[cfg(feature = "dev")]
    pub(crate) texts: Vec<(Prefab, Arc<str>)>,
}

/// An entity of a prefab, as its [`Template`] holds it.
pub(crate) struct Part {
    /// Its ID in the prefab: as the text gives it, or mixed from its instance's root's.
    pub(crate) id: EntityId,
    /// Its handle in the template's world, which references among the parts hold.
    pub(crate) handle: Entity,
    /// For an entity of an instance inside the prefab: the place of that instance's root among
    /// the parts, and the entity's ID in that instance's prefab. That ID mixes from the root's.
    /// `None` for the prefab's own entities. Their ID in an instance mixes from the instance's
    /// root's and their own.
    pub(crate) spawner: Option<(usize, EntityId)>,
    /// Its parent's place among the parts; `None` only for the root.
    pub(crate) parent: Option<usize>,
    /// Its components except `Parent` (`parent` gives it), each a one-row column. References are to
    /// the prefab's entities by their handles in its world.
    pub(crate) row: Row,
}

impl Template {
    /// A stand-in's template: its instances are only their roots.
    fn empty() -> Self {
        Self {
            parts: vec![Part {
                id: EntityId::new(1).expect("not zero"),
                handle: Entity::DEAD,
                spawner: None,
                parent: None,
                row: Vec::new(),
            }],
            max_depth: 0,
            #[cfg(feature = "dev")]
            texts: Vec::new(),
        }
    }

    /// The template of a prefab from its parsed entities `parsed`; `parent_type` is [`Parent`]'s,
    /// and `components` creates each part's one-row columns.
    fn of(
        mut parsed: read::ParsedScene,
        parent_type: ComponentId,
        components: &crate::ecs::table::Components,
    ) -> Self {
        let root = (parsed.entities.iter())
            .position(|entity| entity.parent_index().is_none())
            .expect("a prefab has a root");
        let mut order: Vec<usize> = (0..parsed.entities.len()).collect();
        order.swap(0, root);
        let mut at = vec![0; parsed.entities.len()];
        for (place, &was) in order.iter().enumerate() {
            at[was] = place;
        }
        let mut loaded: Vec<Option<read::Loaded>> = parsed.entities.into_iter().map(Some).collect();
        let mut parts = Vec::with_capacity(order.len());
        for &was in &order {
            let entity = loaded[was].take().expect("each once");
            let parent = entity.parent_index().map(|up| at[up]);
            let row = parsed
                .staging
                .take_entity_row(&entity, Some(parent_type), components);
            parts.push(Part {
                id: entity.id,
                handle: entity.handle,
                spawner: parsed
                    .spawned
                    .get(&(was as u32))
                    .map(|&(by, local)| (at[by], local)),
                parent,
                row,
            });
        }
        Self {
            parts,
            max_depth: parsed.max_depth,
            #[cfg(feature = "dev")]
            texts: Vec::new(),
        }
    }

    /// Whether an instance of it holds what one of `other` does.
    #[cfg(feature = "dev")]
    pub(crate) fn gives_as(&self, other: &Self) -> bool {
        let row = |part: &Part| -> Vec<_> {
            let row = part.row.iter();
            row.map(|(id, column)| (*id, column.value(0))).collect()
        };
        std::ptr::eq(self, other)
            || self.parts.len() == other.parts.len()
                && self.parts.iter().zip(&other.parts).all(|(a, b)| {
                    (a.id, a.spawner, a.parent) == (b.id, b.spawner, b.parent) && row(a) == row(b)
                })
    }

    /// Its parts' places, the root's first and each part's after its parent's. The parts' own order
    /// is by first mention, so a child may come before its parent.
    #[cfg(feature = "dev")]
    pub(crate) fn downward(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.parts.len());
        let mut placed = vec![false; self.parts.len()];
        for part in 0..self.parts.len() {
            // The part and its unplaced ancestors, pushed upward, then reversed to run down.
            let from = order.len();
            let mut at = Some(part);
            while let Some(of) = at.filter(|&of| !placed[of]) {
                placed[of] = true;
                order.push(of);
                at = self.parts[of].parent;
            }
            order[from..].reverse();
        }
        order
    }

    /// The IDs of its parts in the instance rooted at `root`.
    ///
    /// `root` comes first, then each other part's ID, mixed from its instance's root's
    /// ([`id::linked`]).
    ///
    /// Fails with `ecs.bad_id` for the one ID a part mixes to zero under `root`.
    pub(crate) fn ids(&self, root: EntityId) -> Result<Vec<EntityId>> {
        let mut ids = vec![None; self.parts.len()];
        ids[0] = Some(root);
        for part in 1..self.parts.len() {
            self.id_of(part, &mut ids)?;
        }
        Ok(ids.into_iter().map(|id| id.expect("each mixed")).collect())
    }

    /// The ID of part `part`; `ids` holds those mixed so far.
    fn id_of(&self, part: usize, ids: &mut [Option<EntityId>]) -> Result<EntityId> {
        if let Some(id) = ids[part] {
            return Ok(id);
        }
        let of = &self.parts[part];
        let (from, local) = match of.spawner {
            None => (ids[0].expect("the root's"), of.id),
            Some((by, local)) => (self.id_of(by, ids)?, local),
        };
        let Some(id) = id::linked(from, local) else {
            return Err(Error::new(
                codes::ECS_BAD_ID,
                format!(
                    "entity {local} of its prefab mixes to no ID under entity {from}: give it \
                     another ID in the prefab"
                ),
            ));
        };
        ids[part] = Some(id);
        Ok(id)
    }
}

/// A cached prefab template together with its nesting depth (`1` for a leaf prefab, `1 + max` of
/// its children's depths for nested prefabs).
#[derive(Clone)]
struct CachedTemplate {
    template: Arc<Template>,
    depth: usize,
}

/// Parsed prefab templates shared across a world and its copies.
///
/// Keyed by `(assets.revision(), components.revision())`; any change to assets or component types
/// clears all entries on the next access.
#[derive(Default)]
pub(crate) struct TemplateCache {
    revision: Option<(u64, u64)>,
    entries: HashMap<Prefab, CachedTemplate>,
}

impl TemplateCache {
    fn get(&mut self, revision: (u64, u64), prefab: Prefab) -> Option<CachedTemplate> {
        if self.revision != Some(revision) {
            self.entries.clear();
            self.revision = Some(revision);
            return None;
        }
        self.entries.get(&prefab).cloned()
    }

    fn insert(&mut self, revision: (u64, u64), prefab: Prefab, entry: CachedTemplate) {
        if self.revision != Some(revision) {
            self.entries.clear();
            self.revision = Some(revision);
        }
        self.entries.insert(prefab, entry);
    }
}

#[cfg(test)]
thread_local! {
    /// How many prefab texts [`Expanding::template`] has parsed on this thread.
    static TEMPLATES_PARSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many prefab texts [`Expanding::template`] has parsed on this thread.
#[cfg(test)]
pub(crate) fn templates_parsed() -> u64 {
    TEMPLATES_PARSED.with(std::cell::Cell::get)
}

/// Makes prefabs' templates for a load, save or operation.
///
/// It makes each template once, from its text, and none for a prefab that links itself.
#[derive(Default)]
pub(crate) struct Expanding {
    /// The prefabs whose templates are being made, each linking the next.
    making: Vec<Prefab>,
    /// The deepest child template seen while making each prefab in `making`, parallel to it.
    max_child_depth: Vec<usize>,
    /// The texts each prefab in `making` is being made from, parallel to it.
    #[cfg(feature = "dev")]
    used: Vec<Vec<(Prefab, Arc<str>)>>,
    made: HashMap<Prefab, CachedTemplate>,
    /// The text to make each prefab here from, in place of the assets' text, such as a reload's.
    texts: HashMap<Prefab, Arc<str>>,
    /// Whether an earlier build may have read the texts ([`earlier`](Self::earlier)).
    earlier: bool,
    /// What makes the templates that this one can't, if any ([`as_made`](Self::as_made)).
    or_earlier: Option<Box<Expanding>>,
}

impl Expanding {
    /// Makes the templates of the prefabs in `texts` from those, and the rest from the assets.
    #[cfg(feature = "dev")]
    pub(crate) fn with_texts(texts: &[(Prefab, Arc<str>)]) -> Self {
        Self {
            texts: texts.iter().cloned().collect(),
            ..Self::default()
        }
    }

    /// Makes templates from the assets' texts as an earlier build may have read them.
    ///
    /// Components, fields and values the world's types don't take are left out, as a load of that
    /// build's world leaves them out. So the templates are what its instances loaded as.
    #[cfg(feature = "dev")]
    pub(crate) fn earlier() -> Self {
        Self {
            earlier: true,
            ..Self::default()
        }
    }

    /// Makes the templates that the world's instances were made from, for the checks of an undo or
    /// redo: those that this build can't load, as [`earlier`](Self::earlier) does.
    pub(crate) fn as_made() -> Self {
        Self {
            or_earlier: Some(Box::new(Self {
                earlier: true,
                ..Self::default()
            })),
            ..Self::default()
        }
    }

    /// [`earlier`](Self::earlier), from `texts` in place of the assets'.
    #[cfg(feature = "dev")]
    pub(crate) fn earlier_with_texts(texts: &[(Prefab, Arc<str>)]) -> Self {
        Self {
            earlier: true,
            ..Self::with_texts(texts)
        }
    }

    pub(super) fn is_earlier(&self) -> bool {
        self.earlier
    }

    /// Notes that the prefab being made, if any, has an instance of `child` in it.
    fn note_child(&mut self, child: &CachedTemplate) {
        if let Some(parent) = self.max_child_depth.last_mut() {
            *parent = (*parent).max(child.depth);
        }
        #[cfg(feature = "dev")]
        if let Some(used) = self.used.last_mut() {
            for (prefab, text) in &child.template.texts {
                if !used.iter().any(|(noted, _)| noted == prefab) {
                    used.push((*prefab, Arc::clone(text)));
                }
            }
        }
    }

    /// The template of a prefab of `text` that isn't among the assets.
    ///
    /// A save as a prefab uses it to check what it writes. None names it, so it links none of those
    /// it makes.
    ///
    /// Fails if the text fails to load ([`World::load_scene`]).
    #[cfg(feature = "dev")]
    pub(crate) fn text_template(&mut self, world: &World, text: &str) -> Result<Arc<Template>> {
        let scratch = world.scratch();
        let loaded = read::parse(&scratch, text, true, self)?;
        let parent_type = world.component::<Parent>();
        let parent_type = parent_type.expect("every world has registered `Parent`");
        Ok(Arc::new(Template::of(
            loaded,
            parent_type,
            &world.components,
        )))
    }

    /// `prefab`'s template, made on first request.
    ///
    /// The template is its text loaded into a world of `world`'s types and assets. A prefab without
    /// text gets only a stand-in's root.
    ///
    /// Fails with `scene.prefab_cycle` for a prefab that links itself, directly or through those
    /// it links, and with `scene.too_deep` if nesting exceeds [`MAX_PREFAB_DEPTH`]. Fails if the
    /// text fails to load ([`World::load_scene`]), with the message naming the prefab's path.
    pub(crate) fn template(&mut self, world: &World, prefab: Prefab) -> Result<Arc<Template>> {
        // Taken out, so that a prefab linked by one being made fails that one.
        let Some(mut earlier) = self.or_earlier.take() else {
            return self.make(world, prefab);
        };
        let made = match earlier.made.contains_key(&prefab) {
            true => earlier.make(world, prefab),
            false => self.make(world, prefab).or_else(|error| {
                let made = earlier.make(world, prefab);
                made.map_err(|_| error)
            }),
        };
        self.or_earlier = Some(earlier);
        made
    }

    /// [`template`](Self::template), as this one makes it alone.
    fn make(&mut self, world: &World, prefab: Prefab) -> Result<Arc<Template>> {
        let assets = world.assets();
        let path = |prefab: Prefab| assets.prefab_path(prefab).to_owned();
        if let Some(at) = self.making.iter().position(|&making| making == prefab) {
            let through = self.making[at + 1..]
                .iter()
                .map(|&by| format!("`{}`", path(by)));
            let through: Vec<String> = through.collect();
            let message = match through.len() {
                0 => format!("prefab `{}` links itself", path(prefab)),
                _ => format!(
                    "prefab `{}` links itself, through {}",
                    path(prefab),
                    crate::reflect::list(through)
                ),
            };
            return Err(Error::new(codes::SCENE_PREFAB_CYCLE, message));
        }
        if self.making.len() >= MAX_PREFAB_DEPTH {
            return Err(Error::new(
                codes::SCENE_TOO_DEEP,
                format!(
                    "prefab `{}` nests deeper than the {MAX_PREFAB_DEPTH} levels a prefab may",
                    path(prefab)
                ),
            ));
        }
        if let Some(entry) = self.made.get(&prefab).cloned()
            && self.making.len() + entry.depth <= MAX_PREFAB_DEPTH
        {
            self.note_child(&entry);
            return Ok(entry.template);
        }
        let revision = (self.texts.is_empty() && !self.earlier)
            .then(|| (assets.revision(), world.components.revision()));
        if let Some(rev) = revision {
            let cached = {
                let mut cache = world
                    .templates
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                cache.get(rev, prefab)
            };
            if let Some(entry) = cached
                && self.making.len() + entry.depth <= MAX_PREFAB_DEPTH
            {
                self.note_child(&entry);
                let template = Arc::clone(&entry.template);
                self.made.insert(prefab, entry);
                return Ok(template);
            }
        }
        let text = (self.texts.get(&prefab)).or_else(|| assets.prefab_text(prefab));
        let (template, depth) = match text.cloned() {
            None => (Template::empty(), 1),
            Some(text) => {
                let scratch = world.scratch();
                self.making.push(prefab);
                self.max_child_depth.push(0);
                #[cfg(feature = "dev")]
                self.used.push(vec![(prefab, Arc::clone(&text))]);
                #[cfg(test)]
                TEMPLATES_PARSED.with(|count| count.set(count.get() + 1));
                let loaded = read::parse(&scratch, &text, true, self);
                self.making.pop();
                let child_depth = self.max_child_depth.pop().expect("parallel to `making`");
                #[cfg(feature = "dev")]
                let texts = self.used.pop().expect("parallel to `making`");
                let loaded = loaded.map_err(|error| {
                    let message = format!("in prefab `{}`, {error}", path(prefab));
                    error.with_message(message)
                })?;
                let parent_type = world.component::<Parent>();
                let template = Template::of(
                    loaded,
                    parent_type.expect("every world has registered `Parent`"),
                    &world.components,
                );
                #[cfg(feature = "dev")]
                let template = Template { texts, ..template };
                (template, 1 + child_depth)
            }
        };
        let entry = CachedTemplate {
            template: Arc::new(template),
            depth,
        };
        self.note_child(&entry);
        let template = Arc::clone(&entry.template);
        self.made.insert(prefab, entry.clone());
        if let Some(rev) = revision {
            let mut cache = world
                .templates
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.insert(rev, prefab, entry);
        }
        Ok(template)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PrefabRoot, WorldInternal};

    fn register_chain(world: &mut World, prefix: &str, depth: usize) -> Prefab {
        let mut prev = None;
        for level in (0..depth).rev() {
            let name = format!("{prefix}_{level}.prefab");
            let text = match &prev {
                None => "(entities: {\"0000000000000001\": ()})\n".to_owned(),
                Some(child_name) => format!(
                    "(entities: {{\
                        \"0000000000000001\": (), \
                        \"0000000000000002\": (\
                            Parent: (\"0000000000000001\"), \
                            PrefabRoot: (\"{child_name}\"),\
                        ),\
                    }})\n"
                ),
            };
            let prefab = world.assets_mut().add_prefab(
                name.as_str().into(),
                name.as_str().into(),
                Some(text.into()),
            );
            prev = Some(name);
            if level == 0 {
                return prefab;
            }
        }
        unreachable!("depth is positive")
    }

    #[test]
    fn deeply_nested_prefabs_stop_at_max_depth() {
        let mut world = World::seeded(1);
        world.register::<PrefabRoot>().expect("registered");

        let ok_root = register_chain(&mut world, "ok", MAX_PREFAB_DEPTH);
        let template = Expanding::default()
            .template(&world, ok_root)
            .expect("depth at MAX_PREFAB_DEPTH loads");
        assert_eq!(template.parts.len(), MAX_PREFAB_DEPTH);

        let deep_root = register_chain(&mut world, "deep", MAX_PREFAB_DEPTH + 1);
        let error = Expanding::default()
            .template(&world, deep_root)
            .err()
            .expect("depth past MAX_PREFAB_DEPTH is refused");
        assert_eq!(error.code(), codes::SCENE_TOO_DEEP, "{error}");
    }

    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct Tag {
        value: i32,
    }

    fn tag_prefab(root_val: i32, child_val: i32) -> String {
        format!(
            "(entities: {{\
                \"0000000000000001\": (Tag: (value: {root_val})), \
                \"0000000000000002\": (Parent: (\"0000000000000001\"), Tag: (value: {child_val})),\
            }})\n"
        )
    }

    #[test]
    fn cached_template_is_reused_without_reparsing() {
        let mut world = World::seeded(1);
        world.register::<crate::Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<Tag>().expect("registered");

        let prefab = world.assets_mut().add_prefab(
            "unit.prefab".into(),
            "unit.prefab".into(),
            Some(tag_prefab(7, 9).into()),
        );

        let before = templates_parsed();
        let first = Expanding::default()
            .template(&world, prefab)
            .expect("parsed");
        assert_eq!(templates_parsed() - before, 1);

        let second = Expanding::default()
            .template(&world, prefab)
            .expect("cached");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(templates_parsed() - before, 1);

        let r1 = world
            .spawn_prefab(prefab, crate::Transform::IDENTITY)
            .expect("spawned");
        let r2 = world
            .spawn_prefab(prefab, crate::Transform::IDENTITY)
            .expect("spawned");
        assert_eq!(templates_parsed() - before, 1);

        let _saved = world.save_scene(&[r1, r2]).expect("saved");
        assert_eq!(templates_parsed() - before, 1);

        #[cfg(feature = "dev")]
        {
            let child = world.children(r1).expect("alive").next().expect("child");
            assert!(world.overrides(r1).expect("overrides").is_some());
            assert!(world.overrides(child).expect("overrides").is_some());
            assert!(world.overrides(r2).expect("overrides").is_some());
            assert_eq!(templates_parsed() - before, 1);
        }
    }

    #[cfg(feature = "dev")]
    #[test]
    fn cache_invalidates_on_prefab_text_change() {
        let mut world = World::seeded(2);
        world.register::<crate::Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<Tag>().expect("registered");

        let prefab = world.assets_mut().add_prefab(
            "unit.prefab".into(),
            "unit.prefab".into(),
            Some(tag_prefab(1, 2).into()),
        );

        let before = templates_parsed();
        let t1 = Expanding::default().template(&world, prefab).expect("v1");
        assert_eq!(templates_parsed() - before, 1);

        let v2: Arc<str> = tag_prefab(10, 20).into();
        world.assets_mut().set_prefab_text(prefab, v2);

        let t2 = Expanding::default().template(&world, prefab).expect("v2");
        assert_eq!(templates_parsed() - before, 2);
        assert!(!Arc::ptr_eq(&t1, &t2));

        let root = world
            .spawn_prefab(prefab, crate::Transform::IDENTITY)
            .expect("spawned");
        assert_eq!(world.get::<Tag>(root), Some(&Tag { value: 10 }));
        assert_eq!(templates_parsed() - before, 2);
    }

    #[test]
    fn cache_invalidates_on_component_changes() {
        use crate::ecs::Kind;
        use crate::reflect::Value;

        let mut world = World::seeded(3);
        world.register::<PrefabRoot>().expect("registered");
        let prefab = world.assets_mut().add_prefab(
            "plain.prefab".into(),
            "plain.prefab".into(),
            Some("(entities: {\"0000000000000001\": ()})\n".into()),
        );

        let before = templates_parsed();
        let t1 = Expanding::default().template(&world, prefab).expect("t1");
        assert_eq!(templates_parsed() - before, 1);

        world.register::<Tag>().expect("registered");
        let t2 = Expanding::default().template(&world, prefab).expect("t2");
        assert_eq!(templates_parsed() - before, 2);
        assert!(!Arc::ptr_eq(&t1, &t2));

        let id = world
            .declare(
                "ScriptTag",
                "",
                vec![("score".into(), Kind::Number, Value::F64(1.0))],
            )
            .expect("declared");
        let t3 = Expanding::default().template(&world, prefab).expect("t3");
        assert_eq!(templates_parsed() - before, 3);
        assert!(!Arc::ptr_eq(&t2, &t3));

        world
            .redeclare(
                id,
                "",
                vec![("score".into(), Kind::Number, Value::F64(2.0))],
            )
            .expect("redeclared");
        let t4 = Expanding::default().template(&world, prefab).expect("t4");
        assert_eq!(templates_parsed() - before, 4);
        assert!(!Arc::ptr_eq(&t3, &t4));
    }

    #[cfg(feature = "dev")]
    #[test]
    fn refits_sees_new_nested_prefab_without_poisoning_cache() {
        let mut world = World::seeded(4);
        world.register::<crate::Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<Tag>().expect("registered");

        let inner = world.assets_mut().add_prefab(
            "inner.prefab".into(),
            "inner.prefab".into(),
            Some("(entities: {\"0000000000000001\": (Tag: (value: 1))})\n".into()),
        );
        let outer = world.assets_mut().add_prefab(
            "outer.prefab".into(),
            "outer.prefab".into(),
            Some(
                "(entities: {\
                    \"0000000000000001\": (), \
                    \"0000000000000002\": (\
                        Parent: (\"0000000000000001\"), \
                        PrefabRoot: (\"inner.prefab\"),\
                    ),\
                })\n"
                    .into(),
            ),
        );

        let outer_root = world
            .spawn_prefab(outer, crate::Transform::IDENTITY)
            .expect("spawned");
        let inner_root = world
            .children(outer_root)
            .expect("alive")
            .next()
            .expect("inner root");
        assert_eq!(world.get::<Tag>(inner_root), Some(&Tag { value: 1 }));

        // Both outer and inner are now cached.
        let before = templates_parsed();
        let cached_outer = Expanding::default()
            .template(&world, outer)
            .expect("cached outer");
        let cached_inner = Expanding::default()
            .template(&world, inner)
            .expect("cached inner");
        assert_eq!(templates_parsed(), before);

        let new_inner: Arc<str> = "(entities: {\"0000000000000001\": (Tag: (value: 99))})\n".into();
        let refits = world.refits(inner, &new_inner).expect("refits");

        // A failed refit and an unapplied refit must leave the shared cache intact.
        let bad: Arc<str> = "(entities: {".into();
        assert!(world.refits(inner, &bad).is_err());

        let after_refits = templates_parsed();
        let still_outer = Expanding::default()
            .template(&world, outer)
            .expect("still cached outer");
        let still_inner = Expanding::default()
            .template(&world, inner)
            .expect("still cached inner");
        assert_eq!(templates_parsed(), after_refits);
        assert!(Arc::ptr_eq(&cached_outer, &still_outer));
        assert!(Arc::ptr_eq(&cached_inner, &still_inner));

        // Applying `refits` updates the instance spawned from `outer` to `new_inner`.
        world.refit_prefab(refits);
        assert_eq!(world.get::<Tag>(inner_root), Some(&Tag { value: 99 }));
    }

    /// The components of an earlier build, and of the one that reads its texts.
    #[cfg(feature = "dev")]
    mod builds {
        use gg_core::math::Vec2;

        #[derive(Clone, crate::Reflect)]
        pub(super) enum WasFuel {
            Oil,
            Coal,
        }

        #[derive(Clone, crate::Reflect)]
        pub(super) enum Fuel {
            Oil,
            Steam,
        }

        #[derive(Clone, crate::Reflect)]
        pub(super) enum WasCap {
            Off,
            Open,
            Shut(u8),
        }

        #[derive(Clone, crate::Reflect)]
        pub(super) enum Cap {
            Off,
            Open { by: u8 },
            Shut,
        }

        #[derive(Clone, crate::Reflect)]
        pub(super) struct WasTank {
            fuel: WasFuel,
            size: u32,
        }

        #[derive(Clone, crate::Reflect)]
        pub(super) struct Tank {
            fuel: Fuel,
            size: u32,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Engine")]
        pub(super) struct WasEngine {
            fuel: WasFuel,
            tank: WasTank,
            spare: Option<WasFuel>,
            mix: Vec<WasFuel>,
            slots: [WasFuel; 2],
            caps: Vec<WasCap>,
            gears: f64,
            ratio: f64,
            bolts: u32,
            level: i32,
            at: Vec2,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Engine")]
        pub(super) struct Engine {
            fuel: Fuel,
            tank: Tank,
            spare: Option<Fuel>,
            mix: Vec<Fuel>,
            slots: [Fuel; 3],
            caps: Vec<Cap>,
            gears: u8,
            #[reflect(default = 4)]
            ratio: i32,
            #[reflect(default = 9)]
            bolts: u8,
            #[reflect(max = 5)]
            level: i32,
            at: String,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Grade")]
        pub(super) enum WasGrade {
            Low,
            High,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Grade")]
        pub(super) enum Grade {
            Low,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Pair")]
        pub(super) struct WasPair(u8, WasFuel, u8);

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Pair")]
        pub(super) struct Pair(u8, Fuel);

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Mount")]
        pub(super) struct WasMount {
            high: bool,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Lamp")]
        pub(super) struct WasLamp {
            lit: bool,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Lamp")]
        pub(super) struct Lamp {
            lit: bool,
            /// Without a default.
            shade: crate::Prefab,
        }

        #[derive(Clone, crate::Component)]
        #[reflect(name = "Mount")]
        pub(super) enum Mount {
            Low,
        }
    }

    /// A prefab's text from an earlier build gives what an instance from that build loads as, for
    /// each value whose type the build changed. So a refit sees nothing of it as the instance's
    /// own.
    #[cfg(feature = "dev")]
    #[test]
    fn an_earlier_builds_text_gives_what_its_instances_load_as() {
        let text: Arc<str> = "(entities: {\"0000000000000001\": (\
                Engine: (\
                    fuel: Coal, tank: (fuel: Coal, size: 7), spare: Some(Coal), \
                    mix: [Coal, Oil, Coal], slots: [Coal, Oil], caps: [Off, Open, Shut(3)], \
                    gears: 3.0, ratio: 2.5, bolts: 300, level: 8, at: (1.0, 2.0),\
                ), \
                Grade: High, Lamp: (lit: true), Mount: (high: true), Pair: (3, Coal, 4), Transform: (),\
            )})\n"
            .into();
        let of = |register: &dyn Fn(&mut World)| {
            let mut world = World::seeded(1);
            world.register::<crate::Transform>().expect("registered");
            world.register::<PrefabRoot>().expect("registered");
            register(&mut world);
            let (name, text) = ("engine.prefab", Some(Arc::clone(&text)));
            let prefab = world
                .assets_mut()
                .add_prefab(name.into(), name.into(), text);
            (world, prefab)
        };
        let (mut was, prefab) = of(&|world| {
            world.register::<builds::WasEngine>().expect("registered");
            world.register::<builds::WasGrade>().expect("registered");
            world.register::<builds::WasMount>().expect("registered");
            world.register::<builds::WasPair>().expect("registered");
            world.register::<builds::WasLamp>().expect("registered");
        });
        let root = was.spawn_prefab(prefab, crate::Transform::IDENTITY);
        let root = root.expect("spawned");
        let mut saved = Vec::new();
        was.save_packed(&mut saved, None, false).expect("saved");
        let (mut now, prefab) = of(&|world| {
            world.register::<builds::Engine>().expect("registered");
            world.register::<builds::Grade>().expect("registered");
            world.register::<builds::Mount>().expect("registered");
            world.register::<builds::Pair>().expect("registered");
            world.register::<builds::Lamp>().expect("registered");
        });
        now.load_packed(&saved, true).expect("loaded");

        let template = Expanding::earlier().template(&now, prefab).expect("read");
        let given = template.parts[0].row.iter().map(|(component, column)| {
            let name = now.components.name(*component);
            (name.to_owned(), column.value(0))
        });
        let loaded = ["Engine", "Grade", "Lamp", "Mount", "Pair", "Transform"].map(|name| {
            let value = now.get_field(root, name, "").ok();
            value.map(|value| (name.to_owned(), value))
        });
        let mut given: Vec<_> = given.collect();
        given.sort_by(|(a, _), (b, _)| a.cmp(b));
        assert_eq!(given, loaded.into_iter().flatten().collect::<Vec<_>>());
        assert_eq!(
            given.len(),
            3,
            "a component its type doesn't take is left out"
        );
        assert!(Expanding::default().template(&now, prefab).is_err());

        // One whose text reads, but lacks a field that has no default.
        let alone = "(entities: {\"0000000000000001\": (Lamp: (lit: true), Transform: ())})";
        now.assets_mut().set_prefab_text(prefab, alone.into());
        let template = Expanding::earlier().template(&now, prefab).expect("read");
        assert_eq!(template.parts[0].row.len(), 1);
    }

    #[test]
    fn errors_are_never_cached() {
        let mut world = World::seeded(5);
        world.register::<PrefabRoot>().expect("registered");

        let bad_ron = world.assets_mut().add_prefab(
            "bad.prefab".into(),
            "bad.prefab".into(),
            Some("(entities: {".into()),
        );
        let before = templates_parsed();
        for _ in 0..2 {
            let err = Expanding::default()
                .template(&world, bad_ron)
                .err()
                .expect("bad ron fails");
            assert_eq!(err.code(), codes::SCENE_SYNTAX, "{err}");
        }
        assert_eq!(templates_parsed() - before, 2);

        let missing_comp = world.assets_mut().add_prefab(
            "missing.prefab".into(),
            "missing.prefab".into(),
            Some("(entities: {\"0000000000000001\": (Tag: (value: 5))})\n".into()),
        );
        let before = templates_parsed();
        for _ in 0..2 {
            let err = Expanding::default()
                .template(&world, missing_comp)
                .err()
                .expect("unregistered component fails");
            assert_eq!(err.code(), codes::REFLECT_UNKNOWN_TYPE, "{err}");
        }
        assert_eq!(templates_parsed() - before, 2);

        // Registering the missing component immediately succeeds and populates the cache.
        world.register::<Tag>().expect("registered");
        let t1 = Expanding::default()
            .template(&world, missing_comp)
            .expect("now parses");
        assert_eq!(templates_parsed() - before, 3);
        let t2 = Expanding::default()
            .template(&world, missing_comp)
            .expect("cached");
        assert!(Arc::ptr_eq(&t1, &t2));
        assert_eq!(templates_parsed() - before, 3);

        let cycle_a = world.assets_mut().add_prefab(
            "cycle_a.prefab".into(),
            "cycle_a.prefab".into(),
            Some(
                "(entities: {\
                    \"0000000000000001\": (), \
                    \"0000000000000002\": (\
                        Parent: (\"0000000000000001\"), \
                        PrefabRoot: (\"cycle_b.prefab\"),\
                    ),\
                })\n"
                    .into(),
            ),
        );
        world.assets_mut().add_prefab(
            "cycle_b.prefab".into(),
            "cycle_b.prefab".into(),
            Some(
                "(entities: {\
                    \"0000000000000001\": (), \
                    \"0000000000000002\": (\
                        Parent: (\"0000000000000001\"), \
                        PrefabRoot: (\"cycle_a.prefab\"),\
                    ),\
                })\n"
                    .into(),
            ),
        );
        let before = templates_parsed();
        for _ in 0..2 {
            let err = Expanding::default()
                .template(&world, cycle_a)
                .err()
                .expect("cycle fails");
            assert_eq!(err.code(), codes::SCENE_PREFAB_CYCLE, "{err}");
        }
        assert_eq!(templates_parsed() - before, 4);
    }

    #[test]
    fn cached_max_depth_chain_still_rejects_deeper_parent() {
        let mut world = World::seeded(6);
        world.register::<PrefabRoot>().expect("registered");

        // Register both the depth-64 chain and its depth-65 parent before warming so assets'
        // revision stays constant across warming and the depth-65 check.
        let ok_root = register_chain(&mut world, "cached_ok", MAX_PREFAB_DEPTH);
        let too_deep = world.assets_mut().add_prefab(
            "too_deep.prefab".into(),
            "too_deep.prefab".into(),
            Some(
                "(entities: {\
                    \"0000000000000001\": (), \
                    \"0000000000000002\": (\
                        Parent: (\"0000000000000001\"), \
                        PrefabRoot: (\"cached_ok_0.prefab\"),\
                    ),\
                })\n"
                    .into(),
            ),
        );

        let warmed = Expanding::default()
            .template(&world, ok_root)
            .expect("depth 64 warms cache");
        let before = templates_parsed();
        let hit = Expanding::default()
            .template(&world, ok_root)
            .expect("depth 64 hits cache");
        assert_eq!(templates_parsed(), before);
        assert!(Arc::ptr_eq(&warmed, &hit));

        let err = Expanding::default()
            .template(&world, too_deep)
            .err()
            .expect("depth 65 refused even with cached depth-64 child");
        assert_eq!(err.code(), codes::SCENE_TOO_DEEP, "{err}");

        let after_err = templates_parsed();
        let still_hit = Expanding::default()
            .template(&world, ok_root)
            .expect("depth 64 still cached");
        assert_eq!(templates_parsed(), after_err);
        assert!(Arc::ptr_eq(&warmed, &still_hit));
    }

    #[test]
    fn concurrent_scratch_parse_scene_shares_cache() {
        let mut world = World::seeded(7);
        world.register::<crate::Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<Tag>().expect("registered");

        let prefab = world.assets_mut().add_prefab(
            "shared.prefab".into(),
            "shared.prefab".into(),
            Some(tag_prefab(42, 43).into()),
        );
        let scene = "(entities: {\"0000000000000001\": (PrefabRoot: (\"shared.prefab\"))})\n";

        // Cold race across threads.
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let scratch = world.scratch();
                scope.spawn(move || {
                    scratch.parse_scene(scene).expect("parsed");
                });
            }
        });

        // Warm cache shared across threads: zero reparses and identical Arcs.
        let templates: Vec<Arc<Template>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let scratch = world.scratch();
                    scope.spawn(move || {
                        let before = templates_parsed();
                        scratch.parse_scene(scene).expect("parsed from cache");
                        let template = Expanding::default()
                            .template(&scratch, prefab)
                            .expect("cached");
                        assert_eq!(templates_parsed(), before);
                        template
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for template in &templates[1..] {
            assert!(Arc::ptr_eq(&templates[0], template));
        }
    }
}
