//! A UI's tree and data as tools show them.

use gg_core::math::Vec2;

use crate::host::{Data, Key, Rect, UiValue};
use crate::layout::said;
use crate::node::{Kind, Node, Part, Role, States, Tree};
use crate::template::{Holds, Step, Template, Values};
use crate::ui::UiState;

/// A UI as it is now. Making one allocates, so it's for tools.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspected<'a> {
    /// As the last update left them, in the file's order, each after its parent. Without widgets'
    /// own parts, highlights and what's leaving for good.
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
    /// The key of the item it's made from. `None` too once code gave a list other items, until the
    /// next update makes their nodes.
    pub key: Option<Key<'a>>,
    /// Its style's name. Empty without one.
    pub style: &'a str,
    /// The component it's written in.
    pub component: Option<&'a str>,
    /// The names of the states that hold of it, from the strongest, then its flags. Without `pad`
    /// and `keys`, which hold of every node.
    pub states: Vec<&'a str>,
    /// Where it draws, in canvas units from the view's top left.
    pub rect: Rect,
    /// How far its own `offset` and glide move it and what's in it from where layout put it.
    /// Scrolls aren't counted.
    pub offset: Vec2,
    /// What it draws at, those above it counted.
    pub opacity: f32,
    /// Whether it and every node above it show.
    pub visible: bool,
    /// What it says, in the case it draws in: a text's or a control's own, what's typed in a field,
    /// a stepper's or a drop-down's value without one of its own, a prompt's key.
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

/// See [`UiInstance::inspect`](crate::UiInstance::inspect).
pub(crate) fn inspect(ui: &UiState) -> Inspected<'_> {
    Inspected {
        nodes: nodes(ui),
        data: data(ui),
    }
}

fn nodes(ui: &UiState) -> Vec<InspectedNode<'_>> {
    let (tree, template, sheet) = (&ui.tree, &ui.compiled.template, &ui.compiled.sheet);
    let lists = lists(template);
    let mut nodes: Vec<InspectedNode<'_>> = Vec::new();
    // Each of the tree's nodes' place among those listed.
    let mut places = vec![0; tree.nodes.len()];
    let mut at = 0;
    while let Some(node) = tree.nodes.get(at) {
        if node.role != Role::Written {
            at = node.end as usize;
            continue;
        }
        places[at] = nodes.len();
        let from = template.node(node.from);
        let list = lists[node.from.0 as usize].zip(node.item);
        let controls = States::NAMED[..6].iter().copied();
        let flags = (sheet.flags.iter().enumerate()).map(|(i, name)| (&**name, States::flag(i)));
        let holds = controls
            .chain(flags)
            .filter(|(_, state)| node.states.has(*state));
        nodes.push(InspectedNode {
            name: node.name.as_deref(),
            kind: node.kind,
            parent: node.parent.map(|parent| places[parent as usize]),
            key: (list.filter(|_| !ui.model.stale())).map(|(list, item)| ui.model.key(list, item)),
            style: sheet.name(node.style),
            component: from.component.as_deref(),
            states: holds.map(|(name, _)| name).collect(),
            rect: tree.rects[at],
            offset: tree.shown[at].offset + tree.glide[at],
            opacity: tree.opacities[at],
            visible: node.shows,
            text: text(tree, at),
            value: ui.value_of(at as u32),
        });
        at += 1;
    }
    nodes
}

/// The list that the `for` around each step of `template` goes through.
fn lists(template: &Template) -> Vec<Option<u16>> {
    let mut lists = vec![None; template.steps.len()];
    for (at, step) in template.steps.iter().enumerate() {
        if let Step::For { list, end } = step {
            lists[at + 1..*end as usize].fill(Some(*list));
        }
    }
    lists
}

/// What node `at` says, or the part of it that says it.
fn text(tree: &Tree, at: usize) -> Option<&str> {
    if tree.nodes[at].kind == Kind::Text {
        return Some(said(tree, at));
    }
    let inside = at + 1..tree.nodes[at].end as usize;
    let part = |part| {
        let own =
            |node: &Node| node.from == tree.nodes[at].from && node.role == Role::Part(part, 0);
        inside.clone().find(|&at| own(&tree.nodes[at]))
    };
    let says = [Part::Label, Part::Value, Part::Cap, Part::Icon].into_iter();
    let says = says.filter_map(part).map(|at| said(tree, at));
    // A prompt writes on one of the last two, or on its keys.
    let says = says.chain(part(Part::Keys).map(|at| tree.binds.legend(at as u32)));
    says.reduce(|said, next| if said.is_empty() { next } else { said })
}

fn data(ui: &UiState) -> Vec<(&str, InspectedData<'_>)> {
    let slots = ui.compiled.template.slots.iter().enumerate();
    let held = slots.map(|(at, slot)| {
        let at = at as u16;
        let holds = match &slot.holds {
            Holds::One(_) => InspectedData::One(ui.model.slot(at)),
            Holds::List(list) => {
                let item = |item| {
                    let fields = list.fields.iter().enumerate();
                    let fields = fields.map(|(field, (name, _))| {
                        (&**name, ui.model.field(at, item, field as u16))
                    });
                    (ui.model.key(at, item), fields.collect())
                };
                InspectedData::List((0..ui.model.len(at)).map(item).collect())
            }
        };
        (&*slot.name, holds)
    });
    held.collect()
}
