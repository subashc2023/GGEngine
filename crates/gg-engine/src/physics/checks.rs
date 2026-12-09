//! What a load checks of rapier's state in physics text, alike in the plane and in space: one
//! source, compiled into each dimension's module, as joints.rs is.
//!
//! A step follows rapier's handles unchecked: a body's colliders, a collider's body, a joint's
//! bodies. A walk of rapier's sets counts down from the count each set keeps, and an insert takes
//! the first place its free list names. So rapier's state in a snapshot file may hold only what its
//! bodies, characters and joints name.
//!
//! Islands, the broad phase, the narrow phase, solver state and shapes go unchecked. A run reads
//! rapier's state only from its own snapshot files: a world from another run holds none, and its
//! physics is made again from its components (`physics::rebuild`).
//!
//! Each dimension's module names, as this module's parent, `Rapier` (rapier's state), `Jointed`
//! (a joint as the last step left it), `normalized_speed`, and its rapier's `ColliderHandle`,
//! `IntegrationParameters`, `MultibodyJointSet`, `RigidBodyHandle` and `SoftBodySet`.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::Serialize;
use serde::ser::{Impossible, SerializeSeq, SerializeStruct, SerializeStructVariant, Serializer};

use super::{
    ColliderHandle, IntegrationParameters, Jointed, MultibodyJointSet, Rapier, RigidBodyHandle,
    SoftBodySet, normalized_speed,
};
use crate::codes;
use crate::{Entity, Error, Result, Tick, World};

/// A body as physics text names it: its link's or character's entity, its rigid body, and its
/// colliders.
pub(super) type Claim = (Entity, RigidBodyHandle, Vec<ColliderHandle>);

/// rapier's integration parameters as the engine sets them: rapier's own, except a tick's `dt`,
/// and `max_speed` as rapier's speed cap, as each step sets it.
pub(super) fn parameters(max_speed: f32) -> IntegrationParameters {
    let mut parameters = IntegrationParameters {
        dt: Tick::DT.as_secs_f64(),
        ..IntegrationParameters::default()
    };
    parameters.normalized_max_linear_velocity = normalized_speed(max_speed, parameters.length_unit);
    parameters
}

/// Refuses `rapier`, as read from physics text, unless its rigid bodies, colliders and joints are
/// those `claims` and `joints` name, joined as they say.
///
/// - `gravity` is finite.
/// - rapier's rigid bodies, colliders and joints hold as many as they count, and have room. Their
///   free lists name only free places, each once.
/// - rapier's rigid bodies are `claims`' bodies. Each body lists its claim's colliders, and
///   rapier holds no other collider.
/// - Each of rapier's joints is one of `joints`, reached by its handle, joining the bodies that
///   joint names.
/// - rapier holds no multibody joint or soft body, and no body or collider is part of a soft body.
///   No body asks for more solver iterations. The engine makes none of these.
///
/// Each of `claims` names a rigid body of rapier's, and only it does, with its colliders on it.
///
/// # Errors
///
/// - `physics.load`, if any of the above doesn't hold.
pub(super) fn check(
    rapier: &Rapier,
    gravity: &[f32],
    claims: &[Claim],
    joints: &[Jointed],
    world: &World,
) -> Result<()> {
    let refused = |what: String| Error::new(codes::PHYSICS_LOAD, what);
    let who = |entity: Entity| {
        let id = world.id(entity);
        id.map_or_else(|| "an entity gone".to_owned(), |id| format!("entity {id}"))
    };
    if !gravity.iter().all(|it| it.is_finite()) {
        return Err(refused(format!("its gravity isn't finite: {gravity:?}")));
    }
    let never = |what: &str| {
        refused(format!(
            "rapier's state holds {what}, which the engine never makes"
        ))
    };
    if !fresh(&rapier.multibody_joints, &MultibodyJointSet::new()) {
        return Err(never("multibody joints"));
    }
    if !fresh(&rapier.soft_bodies, &SoftBodySet::new()) {
        return Err(never("soft bodies"));
    }
    let faulty = |what: &'static str| move |fault| refused(format!("rapier's {what} {fault}"));
    Arena::count(&rapier.bodies, "bodies").map_err(faulty("rigid bodies"))?;
    Arena::count(&rapier.colliders, "colliders").map_err(faulty("colliders"))?;
    let joint_places =
        Arena::count(&rapier.impulse_joints, "joint_ids").map_err(faulty("joints"))?;
    // The counts are true now, so equal counts make the sets exactly what's named.
    let held = rapier.bodies.len();
    if held != claims.len() {
        let named = claims.len();
        let what = format!("rapier's state holds {held} rigid bodies, and its bodies name {named}");
        return Err(refused(what));
    }
    let mut owners = HashMap::new();
    for (entity, body, own) in claims {
        for &collider in own {
            if owners.insert(collider, *body).is_some() {
                let what = format!("{}'s body names a collider twice", who(*entity));
                return Err(refused(what));
            }
        }
    }
    let held = rapier.colliders.len();
    if held != owners.len() {
        let named = owners.len();
        let what = format!("rapier's state holds {held} colliders, and its bodies name {named}");
        return Err(refused(what));
    }
    let mut listed = HashSet::with_capacity(owners.len());
    for (entity, body, own) in claims {
        let Some(rigid_body) = rapier.bodies.get(*body) else {
            let what = format!("{}'s body names no rigid body of rapier's", who(*entity));
            return Err(refused(what));
        };
        let lists = rigid_body.colliders();
        let its = |collider: &ColliderHandle| owners.get(collider) == Some(body);
        if lists.len() != own.len() || !lists.iter().all(|it| its(it) && listed.insert(*it)) {
            let who = who(*entity);
            let what = format!("{who}'s rigid body lists colliders other than its own");
            return Err(refused(what));
        }
        let soft = rigid_body.soft_body().is_some()
            || rigid_body.soft_cluster().is_some()
            || rigid_body.is_soft_frame();
        let meshed = |collider: &ColliderHandle| {
            let collider = rapier.colliders.get(*collider);
            collider.is_some_and(|it| it.deformable_mesh_ref().is_some())
        };
        if soft || own.iter().any(meshed) {
            let who = who(*entity);
            let what = format!("{who}'s body is part of a soft body, which the engine never makes");
            return Err(refused(what));
        }
        // A step runs an island as many more iterations as any of its bodies asks for.
        let iterations = rigid_body.additional_solver_iterations() != 0
            || rigid_body.additional_pgs_iterations() != 0;
        if iterations {
            let who = who(*entity);
            let what = format!(
                "{who}'s body asks for more solver iterations, which the engine never does"
            );
            return Err(refused(what));
        }
    }
    let named: HashMap<_, &Jointed> = (joints.iter())
        .filter_map(|jointed| Some((jointed.handle?, jointed)))
        .collect();
    let held = rapier.impulse_joints.len();
    if held != named.len() || joint_places != named.len() {
        let named = named.len();
        let what = format!("rapier's state holds {held} joints, and its joints name {named}");
        return Err(refused(what));
    }
    let mut seen = HashSet::with_capacity(named.len());
    for (handle, joint) in rapier.impulse_joints.iter() {
        let Some(jointed) = named.get(&handle).filter(|_| seen.insert(handle)) else {
            let what = "rapier's state holds a joint that no joint names, or names twice";
            return Err(refused(what.to_owned()));
        };
        // A removal by handle takes out the joint the handle reaches.
        let reached = rapier.impulse_joints.get(handle);
        if !reached.is_some_and(|it| std::ptr::eq(it, joint)) {
            let who = who(jointed.entity);
            let what = format!("{who}'s joint's handle reaches another joint in rapier's state");
            return Err(refused(what));
        }
        let bodies = [joint.body1(), joint.body2()];
        if bodies != jointed.bodies {
            let who = who(jointed.entity);
            let what = format!("{who}'s joint joins other bodies in rapier's state than it names");
            return Err(refused(what));
        }
        if !bodies.iter().all(|&body| rapier.bodies.contains(body)) {
            let who = who(jointed.entity);
            let what = format!("{who}'s joint joins a body that rapier's state lacks");
            return Err(refused(what));
        }
    }
    Ok(())
}

/// Whether `set` is written as `new` is: a new set's, as a set nothing was ever put in stays.
fn fresh<T: Serialize>(set: &T, new: &T) -> bool {
    matches!((ron::to_string(set), ron::to_string(new)), (Ok(set), Ok(new)) if set == new)
}

/// One of rapier's arenas, as serde writes it: each place, held (`None`) or free with the next
/// free place, the first free place, and the count of those held.
///
/// rapier keeps its arenas private, so a [`Probe`] reads them from the sets through serde. Why not
/// read the text again into a type of the arena's shape: its time would grow with the square of
/// the text's length, because ron 0.12's parse of a value it skips looks for `..` through all the
/// text after each number.
#[derive(Default)]
struct Arena {
    places: Vec<Option<Option<u32>>>,
    free_list_head: Option<u32>,
    len: usize,
}

impl Arena {
    /// How many places hold something in the arena that `set` holds as its field `field`, once a
    /// walk and an insert can trust it. Else what a walk or an insert would fail at.
    fn count(set: &impl Serialize, field: &'static str) -> Result<usize, String> {
        let mut arena = Self::default();
        let probe = Probe {
            arena: &mut arena,
            at: At::Set(field),
        };
        set.serialize(probe).map_err(|unread| unread.to_string())?;
        arena.fault().map_or(Ok(arena.len), Err)
    }

    /// What a walk or an insert would fail at, if anything.
    ///
    /// A walk counts down from `len`. An insert takes the first free place, and needs one that's
    /// free. With none left, it doubles the places, so it needs at least one.
    fn fault(&self) -> Option<String> {
        if self.places.is_empty() {
            return Some("have no room".to_owned());
        }
        let held = self.places.iter().filter(|place| place.is_none()).count();
        if held != self.len {
            return Some(format!("count {} and hold {held}", self.len));
        }
        let mut listed = vec![false; self.places.len()];
        let mut next = self.free_list_head;
        while let Some(at) = next {
            let at = at as usize;
            match self.places.get(at) {
                Some(&Some(next_free)) if !listed[at] => {
                    listed[at] = true;
                    next = next_free;
                }
                _ => return Some("list a held, missing or repeated place as free".to_owned()),
            }
        }
        None
    }
}

/// What a [`Probe`] is at, in the set it reads.
#[derive(Clone, Copy)]
enum At {
    /// The set: a struct, of which only the field named, the arena, is read.
    Set(&'static str),
    /// The arena: a struct of its places, its first free place and its count.
    Arena,
    /// The places: a sequence.
    Places,
    /// A place: `Free`, with its next free place, or `Occupied`, whose fields are skipped.
    Place,
    /// The first free place, perhaps none.
    Head,
    /// The free place after the last place read, perhaps none.
    Next,
    /// The count.
    Len,
}

/// A serde serializer that reads an [`Arena`] out of the set that holds it, skipping what its
/// places hold. It reads the places as they are, where a walk of rapier's trusts the count.
struct Probe<'a> {
    arena: &'a mut Arena,
    at: At,
}

impl Probe<'_> {
    /// A probe of the same arena at `at`.
    fn at(&mut self, at: At) -> Probe<'_> {
        Probe {
            arena: self.arena,
            at,
        }
    }
}

/// What a [`Probe`] meets that an arena of rapier 0.36's doesn't hold: its layout changed.
#[derive(Debug)]
struct Unread;

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("aren't laid out as a load reads them")
    }
}

impl std::error::Error for Unread {}

impl serde::ser::Error for Unread {
    fn custom<T: fmt::Display>(_: T) -> Self {
        Self
    }
}

/// [`Serializer`] methods for what an arena doesn't hold: each fails.
macro_rules! unread {
    ($($method:ident($($arg:ty),*) -> $ok:ty;)*) => {
        $(fn $method(self, $(_: $arg),*) -> Result<$ok, Unread> {
            Err(Unread)
        })*
    };
}

impl Serializer for Probe<'_> {
    type Ok = ();
    type Error = Unread;
    type SerializeSeq = Self;
    type SerializeTuple = Impossible<(), Unread>;
    type SerializeTupleStruct = Impossible<(), Unread>;
    type SerializeTupleVariant = Impossible<(), Unread>;
    type SerializeMap = Impossible<(), Unread>;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self, Unread> {
        match self.at {
            At::Set(_) | At::Arena => Ok(self),
            _ => Err(Unread),
        }
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self, Unread> {
        match self.at {
            At::Places => Ok(self),
            _ => Err(Unread),
        }
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self, Unread> {
        let place = match (self.at, variant) {
            (At::Place, "Free") => Some(None),
            (At::Place, "Occupied") => None,
            _ => return Err(Unread),
        };
        self.arena.places.push(place);
        Ok(self)
    }

    fn serialize_none(self) -> Result<(), Unread> {
        match self.at {
            At::Head | At::Next => Ok(()),
            _ => Err(Unread),
        }
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Unread> {
        match self.at {
            At::Head | At::Next => value.serialize(self),
            _ => Err(Unread),
        }
    }

    fn serialize_u32(self, value: u32) -> Result<(), Unread> {
        match self.at {
            At::Head => self.arena.free_list_head = Some(value),
            At::Next => match self.arena.places.last_mut() {
                Some(Some(next)) => *next = Some(value),
                _ => return Err(Unread),
            },
            _ => return Err(Unread),
        }
        Ok(())
    }

    fn serialize_u64(self, value: u64) -> Result<(), Unread> {
        match self.at {
            At::Len => {
                self.arena.len = usize::try_from(value).map_err(|_| Unread)?;
                Ok(())
            }
            _ => Err(Unread),
        }
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: &T,
    ) -> Result<(), Unread> {
        Err(Unread)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Unread> {
        Err(Unread)
    }

    unread! {
        serialize_bool(bool) -> ();
        serialize_i8(i8) -> ();
        serialize_i16(i16) -> ();
        serialize_i32(i32) -> ();
        serialize_i64(i64) -> ();
        serialize_u8(u8) -> ();
        serialize_u16(u16) -> ();
        serialize_f32(f32) -> ();
        serialize_f64(f64) -> ();
        serialize_char(char) -> ();
        serialize_str(&str) -> ();
        serialize_bytes(&[u8]) -> ();
        serialize_unit() -> ();
        serialize_unit_struct(&'static str) -> ();
        serialize_unit_variant(&'static str, u32, &'static str) -> ();
        serialize_tuple(usize) -> Impossible<(), Unread>;
        serialize_tuple_struct(&'static str, usize) -> Impossible<(), Unread>;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Impossible<(), Unread>;
        serialize_map(Option<usize>) -> Impossible<(), Unread>;
    }
}

impl SerializeStruct for Probe<'_> {
    type Ok = ();
    type Error = Unread;

    /// Reads the arena's field of a set, and the places, first free place and count of an arena.
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Unread> {
        let at = match (self.at, key) {
            (At::Set(field), key) if key == field => At::Arena,
            (At::Arena, "items") => At::Places,
            (At::Arena, "free_list_head") => At::Head,
            (At::Arena, "len") => At::Len,
            _ => return Ok(()),
        };
        value.serialize(self.at(at))
    }

    fn end(self) -> Result<(), Unread> {
        Ok(())
    }
}

impl SerializeSeq for Probe<'_> {
    type Ok = ();
    type Error = Unread;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Unread> {
        value.serialize(self.at(At::Place))
    }

    fn end(self) -> Result<(), Unread> {
        Ok(())
    }
}

impl SerializeStructVariant for Probe<'_> {
    type Ok = ();
    type Error = Unread;

    /// Reads a free place's next one, and skips what a held place holds.
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Unread> {
        match self.arena.places.last() {
            Some(Some(_)) if key == "next_free" => value.serialize(self.at(At::Next)),
            _ => Ok(()),
        }
    }

    fn end(self) -> Result<(), Unread> {
        Ok(())
    }
}
