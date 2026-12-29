//! World inspection, reflection types, assets, UI trees, and authoring edit types.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Failure, asset};

/// What `entities` takes: which entities to list, and the `fields` to read of each.
///
/// It lists those with component `with`, or all, in the order queries find them. It skips `skip`
/// and takes at most `take`, 100 by default.
///
/// - `roots`: only roots, in the order the world keeps them.
/// - `parent`: only the children of this entity, an ID or a name ([Entities](crate#entities)), in
///   their order. Refused with `api.bad_params` beside `roots`.
/// - `name`: only those whose name, as [`Listed`] has it, holds this text, in any case.
///
/// The filters apply together. An entity that gains or loses a component while the game plays
/// moves in the order queries find them, so pages taken apart may skip it or list it twice.
///
/// A field is a component's type, for the whole component, or its type, `.` and a path as `get`
/// takes it: `Transform`, `Transform.translation`, `Sprite.rect[1]`.
///
/// Each part after `take` is left out when it's the default, so an engine older than it takes the
/// request.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entities {
    #[serde(default)]
    pub with: Option<String>,
    #[serde(default)]
    pub skip: usize,
    #[serde(default = "crate::wire::page")]
    pub take: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub roots: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// An earlier [`EntityList::revision`]; when it matches the world's current revision, answers
    /// [`EntityList::unchanged`] `true` with an empty `entities` page. Refused with `api.bad_params`
    /// alongside any filter or `fields`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// At most this many child IDs per entity; omitted for all children. Allowed alongside `since`.
    /// Refused by engines older than protocol 9.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<usize>,
}

/// What `entities` answers: how many in all, the page, the types' revision, and the list's
/// revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityList {
    pub total: usize,
    pub entities: Vec<Listed>,
    /// 0 from an engine older than revisions of the types.
    #[serde(default)]
    pub types: u64,
    /// Advances whenever living entities, their names, hierarchy, component sets, or component
    /// types change. 0 from an engine older than it.
    #[serde(default)]
    pub revision: u64,
    /// True when [`Entities::since`] matched `revision`, leaving `entities` empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}

/// An entity as `entities` lists it.
///
/// - Its ID.
/// - Its name: its `Name`'s, or else for a model's node the node's name in the model's file.
/// - Its parent's ID, and its children's, in order.
/// - Its components' types, in registration order.
/// - The values of the [`Entities::fields`] asked, by field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listed {
    pub id: String,
    pub name: Option<String>,
    pub parent: Option<String>,
    /// Empty from an engine older than lists of them.
    #[serde(default)]
    pub children: Vec<String>,
    /// How many child IDs were omitted after [`children`](Self::children) when capped.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub children_more: u32,
    pub components: Vec<String>,
    /// A field of a component it lacks is left out. The whole map is left out unless fields were
    /// asked.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub fields: serde_json::Map<String, Value>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What `entity` takes: an entity's ID or name, and optionally a cap on child IDs.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entity {
    pub id: String,
    /// At most this many child IDs; omitted for all children. Refused by engines older than
    /// protocol 9.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<usize>,
}

/// A sphere in world space, as `entity` answers `bounds`, in world units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sphere {
    pub center: [f64; 3],
    pub radius: f32,
}

/// A box along the world's axes, by its least and most corners, as `entity` answers `box`, in world
/// units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Box3 {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// An entity another touched, as `entity` answers `touching`.
///
/// It has the entity's ID, its name, and whether either's collider is a sensor, so they overlap
/// rather than push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Touching {
    pub id: String,
    pub name: Option<String>,
    pub sensor: bool,
}

/// What `entity` answers under `instance`, for an instance's entity: its root or one its prefab
/// gives.
///
/// - `root`, `prefab`: the root of the outermost instance whose prefab gives it, or its own root if
///   none does. Then that instance's prefab, by path from the asset root;
/// - `link`: likewise its own prefab, if it's an instance's root, nested or not. Only an outermost
///   instance's root unlinks;
/// - `overrides`: each component the prefab gives it that differs, by type name, with the differing
///   fields. A struct of named fields lists them by name, as a scene saves them; else `""` stands
///   for the whole component. Each is a path `revert` takes;
/// - `added`: the components the prefab doesn't give it, which a scene saves whole. The instance's
///   own components aren't listed: a root's `Transform` and `PrefabRoot`, and a `Parent`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instanced {
    pub root: String,
    pub prefab: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default)]
    pub overrides: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub added: Vec<String>,
}

/// What `save_prefab` takes: the entity `id` (an ID or name) to save with its descendants, and the
/// prefab's `path`, if any.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavePrefab {
    pub id: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// What `save_prefab` answers: the prefab's path, its name, and the ticks run as the link applied.
///
/// The path is from the asset root, as [`Status::scene`](crate::Status::scene) names files. The
/// name is its asset ID or else its path, as values name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPrefab {
    pub path: String,
    pub name: String,
    pub ticks: u64,
}

/// The field `get` and `explain` read by entity ID or name, component type and path.
///
/// A path is `translation.x` or `rect[1]`, for example, or empty for the whole component.
///
/// A path may instead follow the type and `.`, as `Transform.translation`, like `entities` takes
/// fields. A path in `path` too goes after that one. `Operation::Set` and `Operation::Revert` take
/// paths the same way.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub id: String,
    pub component: String,
    #[serde(default)]
    pub path: String,
    /// Ask `get` for a [`Reading`] instead of the bare JSON value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
}

/// A `get` with `context`, including the ID a name resolved to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub id: String,
    pub value: Value,
    pub observation: crate::Observation,
}

/// What `explain` knows about a [field](Field) at one tick.
///
/// - `live` is what `get` reads. While a `copy` plays, `authored` is the value on the same ID in
///   its scene as edited, which a scene save writes. That's the world as edited, which `stop`
///   returns to, or the other scene the copy changed to
///   ([`Status::playing_scene`](crate::Status::playing_scene)).
/// - `authored` is absent if that scene has no such entity, component or readable field.
///   An option set to `None` is present as JSON `null`.
/// - `default` is the value at this path in a default component, when one exists.
/// - `scene` locates a value given explicitly in that scene's file.
///   Equality between the three readings doesn't establish what wrote a value.
/// - `declared` is the game's description of the field's use, independent of the readings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Explanation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<crate::Observation>,
    pub id: String,
    pub component: String,
    pub path: String,
    pub ticks: u64,
    pub copy: bool,
    pub live: Value,
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub authored: Option<Value>,
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<FieldUse>,
}

/// A named scalar field written directly in a scene, as the game last applied its text.
///
/// `path` is relative to the asset root. `line` counts from 1. A newer file on disk can differ.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneField {
    pub path: String,
    pub line: usize,
    pub value: Value,
}

/// What a game says a field controls, where its code uses it and which test exercises it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldUse {
    pub action: String,
    pub units: String,
    pub consumer: String,
    pub test: String,
}

/// What `types` takes: which types to describe, and whether with their docs.
///
/// - `names`: component types or named types. Without any, every component type is described.
///   With some, only those, and the named types they hold, through every field and variant. A name
///   that no component or named type has is refused with `reflect.unknown_type`.
/// - `docs`: whether types and fields carry their docs, true by default. Without them the answer
///   holds only the types' shapes, a fraction of its size.
///
/// Each part is left out when it's the default, so an engine older than it takes the request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Describe {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(default = "crate::wire::yes", skip_serializing_if = "Clone::clone")]
    pub docs: bool,
}

impl Default for Describe {
    fn default() -> Self {
        Self {
            names: Vec::new(),
            docs: true,
        }
    }
}

/// What `types` answers: the component types, the named types they hold, and their revision.
///
/// - `components`: in registration order.
/// - `types`: the named types, structs and enums, that the components are and hold, in description
///   order, each name unique.
/// - `revision`: changes with each change to them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Types {
    pub components: Vec<ComponentInfo>,
    pub types: Vec<TypeInfo>,
    /// 0 from an engine older than revisions of the types.
    #[serde(default)]
    pub revision: u64,
}

/// A component type: its name, as its description has it, and its default.
///
/// The default is the value an `add` without a value gives it. Else `refused` is the failure of
/// making one, as when it holds an entity, because an entity has no default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<Failure>,
}

/// A named type as reflection describes it: `{"name":"Spin","doc":...,"shape":{"struct":
/// {"fields":[...],"tuple":false}}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypeInfo {
    pub name: String,
    /// Its doc comment, its lines joined into paragraphs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc: String,
    pub shape: Shape,
}

/// What a named type holds: a struct's fields, a tuple struct's named `0`, `1` and so on; an enum's
/// variants; or, `"opaque"`, nothing values give or take except `(opaque)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Struct { fields: Vec<FieldInfo>, tuple: bool },
    Enum(Vec<VariantInfo>),
    Opaque,
}

/// A struct's or variant's field.
///
/// - `name`: its name, which paths use.
/// - `type`: its type.
/// - `min`, `max`: the least and most its numbers, vectors' components and elements may be.
/// - `show`: how the Inspector shows it.
/// - `doc`: its doc comment.
/// - `default`: its own default, if its description gives one. It may be `null`, as an option's.
///   Without one, its type's default applies, as gg-engine's `Types::field_default` makes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Bound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Bound>,
    #[serde(default, skip_serializing_if = "Show::is_plain")]
    pub show: Show,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc: String,
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Value>,
}

/// An enum's variant, its fields a tuple's if `tuple`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VariantInfo {
    pub name: String,
    pub fields: Vec<FieldInfo>,
    pub tuple: bool,
}

/// A field's type.
///
/// `"bool"`, `{"int":{"bits":32,"signed":true}}`, `"f32"`, `"f64"`, `"string"`, `"vec2"`, `"vec3"`,
/// `"vec4"`, `"dvec3"` (three `f64`s, as an entity's translation), `"quat"`, `"entity"`,
/// `"texture"`, `"model"`, `"font"`, `"prefab"`, `{"option":...}`, `{"list":...}`, `{"array":[...,
/// 4]}`, `{"named":"Transform"}`, a type `types` describes, or `"opaque"`, a field reflection
/// leaves as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Type {
    Bool,
    Int { bits: u8, signed: bool },
    F32,
    F64,
    String,
    Vec2,
    Vec3,
    Vec4,
    Dvec3,
    Quat,
    Entity,
    Texture,
    Model,
    Font,
    Prefab,
    Option(Box<Type>),
    List(Box<Type>),
    Array(Box<Type>, u32),
    Named(String),
    Opaque,
}

/// A field's `min` or `max`, as written: `{"int":-3}` or `{"float":0.5}`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bound {
    Int(i128),
    Float(f64),
}

/// How the Inspector shows a field: `"plain"`; `"degrees"`, an `f32` of radians in degrees; or
/// `"color"`, a `vec3` or `vec4` of linear color.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    #[default]
    Plain,
    Degrees,
    Color,
}

impl Show {
    fn is_plain(&self) -> bool {
        *self == Self::Plain
    }
}

/// What `hash` answers: the world's content and layout hashes, 16 hex digits each, as recordings
/// write them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hash {
    pub content: String,
    pub layout: String,
}

/// What `assets` takes: the assets of `kind`, or all, in path order, skipping `skip` and taking at
/// most `take`, 100 by default.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assets {
    #[serde(default)]
    pub kind: Option<asset::AssetKind>,
    #[serde(default)]
    pub skip: usize,
    #[serde(default = "crate::wire::page")]
    pub take: usize,
}

/// What `assets` answers: how many of the kind in all, the page, and every ID file of the kind
/// whose asset isn't there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetList {
    pub total: usize,
    pub assets: Vec<ListedAsset>,
    pub orphans: Vec<ListedOrphan>,
}

/// An asset as `assets` lists it.
///
/// - `id`: 16 hex digits, or `None` while it has none.
/// - `path`: from the asset root, as [`Status::scene`](crate::Status::scene) names files, spelled
///   as on disk.
/// - `kind`.
/// - `loaded`: whether a layer has added it, by any path.
/// - `loaded_sha256`: the SHA-256 of the PNG or JPEG bytes the loader decoded and accepted.
///   Absent for a stand-in, other assets and older games. A failed reload keeps the previous
///   digest. Acceptance says nothing about GPU upload or drawing.
/// - `problem`: what's wrong with its ID file. It says why the asset has no ID, or why its ID isn't
///   the one its file holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedAsset {
    pub id: Option<String>,
    pub path: String,
    pub kind: asset::AssetKind,
    pub loaded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Failure>,
}

/// An ID file whose asset isn't there, as after a rename that left it behind.
///
/// It has its path from the asset root, its asset's kind, and the ID it holds, `None` if it doesn't
/// read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedOrphan {
    pub path: String,
    pub kind: asset::AssetKind,
    pub id: Option<String>,
}

/// What `ui` answers: the view's size in pixels, and each UI the layers added, in that order.
///
/// Nodes' `pixels` are in the view's pixels. The size is as the last frame handed it off, or 1,920
/// by 1,080 before one has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiList {
    pub view: [u32; 2],
    pub uis: Vec<ListedUi>,
}

/// A UI as `ui` lists it.
///
/// - `name`: the name its layer gave it.
/// - `asset`: its file's name, as values name a texture.
/// - `path`: its file's path from the asset root, as [`Status::scene`](crate::Status::scene) names
///   files.
/// - `theme`: the run's theme, by its path from the asset root. `None` for the engine's own alone.
/// - `drawn`: whether the last frame handed off drew anything of it.
/// - `showing`: whether it's shown, or hidden and still leaving.
/// - `runs`: how many runs of draws the last frame handed off took for it. A run starts where the
///   shader or the clip changes.
/// - `input`: whether it takes input.
/// - `focus`: the focused button's or widget's name.
/// - `data`: each name its file declares, with the value it holds. A color is `[r, g, b, a]`,
///   linear. A list is an array of its items, each an object of its `key` and its fields.
/// - `nodes`: in file order, each after its parent. Empty for a UI that isn't `showing`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ListedUi {
    pub name: String,
    pub asset: String,
    pub path: String,
    pub theme: Option<String>,
    pub drawn: bool,
    pub showing: bool,
    pub runs: usize,
    pub input: bool,
    pub focus: Option<String>,
    pub data: serde_json::Map<String, Value>,
    pub nodes: Vec<UiNode>,
}

/// A UI's node as `ui` lists it:
///
/// - `name`, if its file gives one, with its item's key after a colon where a `for` made it; its
///   `kind`; its `parent`'s place among the nodes, `None` at the top;
/// - `key`: the key of the list's item it's made for. `style`: its style's name. `component`: the
///   one it's written in. Each is left out where it has none;
/// - its rectangle, `[x, y, width, height]` from the view's top left, +Y down. `rect` is in canvas
///   units, 1,080 to the view's height. `pixels` is in view pixels as a capture's PNG has them. A
///   scrolled list's children are where it scrolled them;
/// - `visible`: the node and each node above it are visible. A hidden node's rectangle has no
///   size;
/// - `text`: what a text or a control says, what's typed in a text field, or the choice of a
///   stepper or a drop-down. `value`: what a widget holds, except a text field;
/// - for a button or a widget, whether it's `disabled`, `focused`, or held `pressed`. A drop-down
///   is `pressed` while its options are open;
/// - `states`: the names of the states that hold of it, its flags and its control's too, as its
///   style's blocks name them;
/// - `opacity`: what it draws at, those above it counted. Left out at 1;
/// - its `offset`, `[x, y]` in canvas units, when it and what's in it are moved from where layout
///   put them. `rect` and `pixels` show the moved place. Left out while zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    pub name: Option<String>,
    pub kind: UiKind,
    pub parent: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    pub rect: [f32; 4],
    pub pixels: [f32; 4],
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<UiValue>,
    #[serde(default, skip_serializing_if = "crate::wire::is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "crate::wire::is_false")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "crate::wire::is_false")]
    pub pressed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    #[serde(
        default = "crate::wire::opaque",
        skip_serializing_if = "crate::wire::is_opaque"
    )]
    pub opacity: f32,
    #[serde(default, skip_serializing_if = "crate::wire::is_zero")]
    pub offset: [f32; 2],
}

/// A UI node's kind, as its file names it. gg-ui's reference says what each is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiKind {
    Row,
    Column,
    Stack,
    Scroll,
    Text,
    Image,
    Bar,
    Spacer,
    Area,
    Prompt,
    Button,
    Toggle,
    Slider,
    Stepper,
    Dropdown,
    Field,
}

/// What a UI widget holds, as `{"number": 0.5}`.
///
/// It's a slider's number, whether a toggle is on, or the choice of a stepper or a drop-down by its
/// place among the options, from 0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiValue {
    Number(f32),
    On(bool),
    Choice(usize),
}

/// What `press` takes: the button or widget to click, its UI, and the ticks to run after.
///
/// `ui` is the name the UI's layer gave it, needed only where several UIs have a node of the name.
/// `ticks` runs from 1 to 10,000.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Press {
    pub node: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks: Option<u64>,
}

/// What `press` answers.
///
/// - `ui`, `node`: the UI and node clicked.
/// - `at`: the view pixel clicked, from its top left.
/// - `events`: what the UIs gave their layers of the click, in order, and of the Enter that steps a
///   stepper whose arrows aren't at its middle.
/// - `ticks`: the ticks run as it answered, as [`Status::ticks`](crate::Status::ticks).
///
/// A click may give no events, for example when a focused drop-down opens.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pressed {
    pub ui: String,
    pub node: String,
    pub at: [f64; 2],
    pub events: Vec<UiEvent>,
    pub ticks: u64,
}

/// What a UI gave its layer of input: the UI's name, what happened, and of which node.
///
/// - `node`: every kind has one except `next`, `alt` and `back`.
/// - `value`: what a widget took, for `changed`. A text field's text is its node's text, which `ui`
///   lists.
/// - `by`: which way, -1 or 1, for `stepped` and `next`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    pub ui: String,
    pub kind: UiEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<UiValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<i32>,
}

/// What a UI's input did.
///
/// - `pressed`: a button was pressed, or Enter in a text field.
/// - `focused`: the focus moved to a node.
/// - `changed`: a widget took a value.
/// - `stepped`: a widget whose value is code's was stepped, such as a stepper without options.
/// - `next`: another tab was asked for. `alt` and `back`: those controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiEventKind {
    Pressed,
    Focused,
    Changed,
    Stepped,
    Next,
    Alt,
    Back,
}

/// An authoring change to the world, as `apply` takes it.
///
/// Written `{"set":{"id":...,"component":...,"path":...,"value":...}}`: a key naming it, holding an
/// object of what it takes. It names entities by ID or name ([Entities](crate#entities)), and
/// carries values as [Values](crate#values) say. An entity ID inside a value can name a target
/// created earlier in the same edit. Each world resolves the ID as it applies that operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Spawns an entity with `components`, by type name, each its whole value.
    ///
    /// The entity is the last of `parent`'s children, or a root. Its ID is `id`, or one drawn,
    /// which [`Applied`] gives.
    Create {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        parent: Option<String>,
        #[serde(default)]
        components: serde_json::Map<String, Value>,
    },
    /// Spawns a copy of entity `id` and its descendants, the copy the last of its parent's
    /// children.
    ///
    /// Components are copied as they are, with references among them pointing to the copies. Each
    /// exclusive field (as a camera's `primary`) is false. IDs are `copies`, `id`'s copy's first,
    /// each parent's before its children's. Otherwise they're drawn ones, which [`Applied`] gives.
    Duplicate {
        id: String,
        #[serde(default)]
        copies: Vec<String>,
    },
    /// Despawns entity `id` and its descendants.
    Delete { id: String },
    /// Gives entity `id` a `component` it hasn't: `value`, or the type's default.
    Add {
        id: String,
        component: String,
        #[serde(default)]
        value: Option<Value>,
    },
    /// Takes entity `id`'s `component` away.
    Remove { id: String, component: String },
    /// Sets the field at `path`, such as `translation.x`, of entity `id`'s `component` to `value`.
    ///
    /// An empty path sets the whole component. An exclusive field set true is made false on every
    /// other entity with the component.
    Set {
        id: String,
        component: String,
        #[serde(default)]
        path: String,
        value: Value,
    },
    /// Makes entity `id` the last of `parent`'s children, or a root for `null`.
    ///
    /// It keeps its `Transform`, so it moves with its new parent. With `in_place`, it keeps its
    /// place in the world, like an editor's reparent does. The same edit then sets its transform
    /// to its place in the new parent's space, as the operations before it left the two. While a
    /// copy plays, the copy and the world as edited each keep the place they have it at. Any shear
    /// between them is lost.
    Reparent {
        id: String,
        /// Required, `null` for a root, so that one left out isn't treated as a root.
        #[serde(deserialize_with = "Option::deserialize")]
        parent: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        in_place: bool,
    },
    /// Unlinks the prefab instance rooted at entity `id`, taking its `PrefabRoot` away.
    ///
    /// Its entities stay as they are, under their IDs, and are its own from then on.
    Unlink { id: String },
    /// Sets the field at `path` of entity `id`'s `component` to what the instance's prefab has
    /// there.
    ///
    /// An empty path sets the whole component. It works for an instance's root, on all except its
    /// own `Transform`, or for an entity an instance's prefab gives.
    Revert {
        id: String,
        component: String,
        #[serde(default)]
        path: String,
    },
}

/// What `apply` takes: an edit's operations, applied in order, and a `gesture`.
///
/// `gesture` numbers a client's gesture, such as a drag or a number typed. It's the same for all
/// the gesture's sets.
///
/// - A gesture's sets join the client's last edit if the same gesture made that, so the gesture
///   undoes whole, whatever fields and entities it sets. After another author's set of one of its
///   fields, it goes on as another edit.
/// - Any other edit of the client's that reaches the world ends the gesture, refused there or not.
///   An edit refused as it's read (a bad ID, an unknown type, a value of another kind) doesn't.
/// - A client's edits are those of every connection of its name. So a gesture's number must be
///   unique across them, as one counted from a random start is.
/// - With a gesture, an apply is only sets, each of one component's field, no two of one entity.
///   Otherwise it's refused with `api.bad_params`. Sets of several fields go in an apply each.
/// - While a copy plays, a gesture's set of a tile map's rows changes the world as edited only in
///   the tiles it changes, because the game may have changed others.
///   - A set of all the rows (`tiles`) is compared with the gesture's last set of them, so a stroke
///     draws on the rows as it found them. A set of one row is compared with the row as it is, and
///     the next set of all that map's rows with the rows as they are.
///   - The game's own world, copy or not, takes each set of all the rows that follows another so
///     too. What the game or another client changed as the gesture went on stays, such as craters.
///   - A set that moves tiles, by fewer rows or by one row of another length, passes all it holds
///     from its first change to its last.
///   - A tile set, then set back as the game has it, counts as changed.
///
/// `play` changes only the copy a project's game plays, like its ticks do. So a test's setup stays
/// out of the world as edited: `stop` drops it, and a scene save leaves it out.
///
/// - Undoing or redoing it steps only the copy too.
/// - Where no copy plays, as in a game that isn't a project's, it's any edit unless guarded by
///   `expect`.
/// - It's refused while the game is stopped (`api.stopped`), as no copy plays.
/// - It's refused with a gesture (`api.bad_params`).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    pub operations: Vec<Operation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gesture: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub play: bool,
    /// Require the edit revision from an [observation](crate::Observation) in a local game.
    ///
    /// A mismatch refuses the whole request with `api.stale_revision`. This and `preview`
    /// need `read` of the world and return a [`Change`] on success.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub if_revision: Option<String>,
    /// Validate on private world copies. Loads no assets and joins no gesture.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
    /// Guard a single `set` with the value the author read.
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub expect: Option<Expected>,
}

/// Values a single `set` must find before it changes either world.
///
/// Give the ID from `explain` to keep the same target across a rename. A name selects the entity
/// bearing it when the edit applies. Both worlds check that entity's ID.
///
/// - `value` checks the current world. A kept edit also checks the same value in the world as
///   edited unless `authored` gives its value separately. For example, `{"value":12,"authored":11}`
///   guards keeping a change tried in play.
/// - `play` checks only the copy and requires one. `authored` requires both worlds and a kept edit.
/// - Values are read by the field's type and compared as `get` writes them, including `null`.
///   A mismatch refuses the edit with `api.stale_value`. A missing target fails like `get`.
/// - Checking needs `read` of the component. Networked games refuse it with `net.no_edit`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub value: Value,
    #[serde(
        default,
        deserialize_with = "crate::wire::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub authored: Option<Value>,
}

/// What `apply` answers: the ticks run as the edit applied, and the IDs its creates and duplicates
/// spawned, in order.
///
/// The next tick is the first after the edit.
///
/// While a copy plays, the edit is kept by the world as edited, or by the scene `kept_in` names
/// where the copy has changed to another ([`Status::also_unsaved`](crate::Status::also_unsaved)).
///
/// `not_kept` is there only where a copy plays and what keeps its edits refused the edit the copy
/// took. It's the refusal, `play.not_kept`, naming the reason: a stop drops the edit, and a scene
/// save leaves it out. An edit of the copy alone (`play`) has neither.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    /// The local outcome for a preview or an edit guarded by revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<Change>,
    pub ticks: u64,
    pub entities: Vec<String>,
    /// The process and its number for this edit, for a crash's [`EditsAtRisk`](crate::events::EditsAtRisk).
    /// Older engines and empty edits give neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<u64>,
    /// The scene that keeps the edit, from the asset root, where it isn't the open scene.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_in: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_kept: Option<Failure>,
}

/// What a revision-guarded edit did, or what a preview would do.
///
/// A preview leaves the current revision and dirty state untouched. Its IDs aren't reserved.
/// A commit records no file save or recovery snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub before: String,
    pub revision: String,
    pub preview: bool,
    pub target: EditTarget,
    /// The first 64 operations' entity IDs in log order. A duplicate names the new root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub targets_more: u32,
    /// The current world's field writes tracked for undo, including implicit reference clears.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldWrite>,
    /// How many more writes the log tracked beyond the first 64.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fields_more: u32,
    pub scene: Option<String>,
    pub unsaved: bool,
    pub author: String,
    /// One-based place in this author's history, shared by a gesture. Absent for previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<usize>,
}

/// The worlds taking the edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditTarget {
    /// Both the playing copy and the world as edited.
    Both,
    /// Only the playing copy, by request or because the edit wasn't kept.
    Play,
    /// A game without a playing copy.
    Current,
}

/// A field an undo could write back. An empty path covers the whole component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldWrite {
    pub id: String,
    pub component: String,
    pub path: String,
}

/// What `undo` and `redo` take: whose last edit, and whether to force it.
///
/// `author` names whose edit, and is the client's own without one. `force` forces it over other
/// authors' later sets of what it changes.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

/// An edit, as `undo`, `redo` and `edits` give it: its author and operations in words, such as
/// ``set `Spin.speed` of 2b7e151628aed2a6``.
///
/// `changed`, of an undo or redo: how what it gave back differs from what an edit took out,
/// because the game restarted in between with types or assets that had changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub author: String,
    pub operations: Vec<String>,
    /// The scene that took the step, where it isn't the open scene, as [`Applied::kept_in`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_in: Option<String>,
    /// Why only the playing copy took the step, as [`Applied::not_kept`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_kept: Option<Failure>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

/// What `edits` takes: whose edits, by author name, and how many of each log's last.
///
/// - `author`: without one, every author's.
/// - `last`: the most edits of each list, `done` and `undone`, to answer, those `undo` and `redo`
///   would step first. Without it, all. Left out when `None`, so an engine older than it takes the
///   request.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edits {
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
}

/// What `edits` answers: each author's log.
///
/// The logs are in the order the authors first edited. They're of the world the game runs, since a
/// world last took its place, as a restore does. `play` gives the copy copies of the logs, and
/// `stop` brings back the world as edited's logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub authors: Vec<Authored>,
}

/// An author's log: the operations, in words, of each edit `undo` and `redo` step through.
///
/// - `done`: each edit `undo` steps back through, the first applied first, so `undo` undoes the
///   last.
/// - `undone`: each edit `redo` steps through, the last undone last.
/// - `done_more`, `undone_more`: how many earlier edits of each list [`Edits::last`] left out.
///
/// A log keeps an author's last 1,000 edits done. Older ones are dropped, so `undo` can't reach
/// them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authored {
    pub author: String,
    pub done: Vec<Vec<String>>,
    pub undone: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "crate::wire::is_no_count")]
    pub done_more: usize,
    #[serde(default, skip_serializing_if = "crate::wire::is_no_count")]
    pub undone_more: usize,
}
