//! A UI's tree and data as tools show them.
//!
//! Package G writes this module's body. Its types are the tool API's to read.

use gg_core::math::Vec2;

use crate::host::{Data, Key, Rect, UiValue};
use crate::node::Kind;
use crate::ui::UiState;

/// A UI as it is now. Making one allocates, so it's for tools.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspected<'a> {
    /// In the file's order, each after its parent. Without widgets' own parts and highlights.
    pub nodes: Vec<InspectedNode<'a>>,
    /// Each name that `data` declares, in order, with what it holds.
    pub data: Vec<(&'a str, InspectedData<'a>)>,
}

/// A node as tools show it.
#[derive(Clone, Debug, PartialEq)]
pub struct InspectedNode<'a> {
    /// Its whole name, its item's key included.
    pub name: Option<&'a str>,
    pub kind: Kind,
    /// Its parent's place among the nodes.
    pub parent: Option<usize>,
    /// The key of the item it's made from.
    pub key: Option<Key<'a>>,
    /// Its style's name. Empty without one.
    pub style: &'a str,
    /// The component it's written in.
    pub component: Option<&'a str>,
    /// The names of the states that hold of it, its flags too.
    pub states: Vec<&'a str>,
    /// Where it draws, in canvas units from the view's top left.
    pub rect: Rect,
    /// How far it's moved from where layout put it.
    pub offset: Vec2,
    /// What it draws at, those above it counted.
    pub opacity: f32,
    /// Whether it and every node above it show.
    pub visible: bool,
    /// What it says, or what's typed in it.
    pub text: Option<&'a str>,
    /// What it holds, if it's a widget.
    pub value: Option<UiValue>,
}

/// What a name of `data` holds.
#[derive(Clone, Debug, PartialEq)]
pub enum InspectedData<'a> {
    One(Data<'a>),
    /// Its items, each its key and its fields.
    List(Vec<(Key<'a>, Vec<(&'a str, Data<'a>)>)>),
}

/// See [`Ui::inspect`](crate::Ui::inspect).
pub(crate) fn inspect(_ui: &UiState) -> Inspected<'_> {
    Inspected::default()
}
