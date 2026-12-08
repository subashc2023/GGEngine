//! Files, data and input changed at random over many frames.
//!
//! After each frame the tree must be what a UI made anew from the same file and data has, with the
//! state of each node that stayed, and only its own.

use std::collections::{HashMap, HashSet};

use super::*;
use crate::host::{Key, UiValue};
use crate::layout;
use crate::template::{Holds, Values, Written, cased};

const SEEDS: u64 = 24;
const FRAMES: usize = 50;

/// Numbers that look random, the same each run.
struct Chance(u64);

impl Chance {
    fn below(&mut self, most: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % most.max(1)
    }

    /// Whether one of so many chances in ten came up.
    fn often(&mut self, tenths: usize) -> bool {
        self.below(10) < tenths
    }

    fn word(&mut self) -> String {
        let letters = ["a", "é", "木", "B", " "];
        (0..self.below(9)).map(|_| letters[self.below(5)]).collect()
    }
}

/// A part of a random file.
#[derive(Clone, Debug)]
enum Piece {
    Node {
        id: u32,
        named: bool,
        kind: &'static str,
        /// Which of the kind's texts and properties it has.
        with: usize,
        inside: Vec<Self>,
    },
    For(usize, Vec<Self>),
    If(usize, Vec<Self>, Vec<Self>),
    Card(u32, bool, Vec<Self>),
}

/// The kinds that hold nodes come first.
const KINDS: [&str; 15] = [
    "row", "column", "stack", "scroll", "button", "toggle", "slider", "stepper", "text", "text",
    "bar", "image", "prompt", "field", "dropdown",
];

impl Piece {
    fn new(chance: &mut Chance, ids: &mut u32, depth: usize, listed: bool) -> Self {
        *ids += 1;
        let id = *ids;
        let mut some = |chance: &mut Chance, listed| {
            let count = if depth < 3 { chance.below(4) } else { 0 };
            (0..count)
                .map(|_| Self::new(chance, ids, depth + 1, listed))
                .collect::<Vec<_>>()
        };
        match chance.below(12) {
            0 | 1 if !listed => {
                let list = chance.below(2);
                Self::For(list, some(chance, true))
            }
            2 | 3 => {
                let flag = chance.below(3);
                let then = some(chance, listed);
                Self::If(flag, then, some(chance, listed))
            }
            4 => Self::Card(id, chance.often(5), some(chance, listed)),
            _ => {
                let kind = chance.below(KINDS.len());
                Self::Node {
                    id,
                    named: chance.often(6),
                    kind: KINDS[kind],
                    with: chance.below(4),
                    inside: if kind < 8 {
                        some(chance, listed)
                    } else {
                        Vec::new()
                    },
                }
            }
        }
    }

    fn insides(&mut self) -> Vec<&mut Vec<Self>> {
        match self {
            Self::Node { inside, kind, .. } => {
                let holds = KINDS[..8].contains(kind);
                holds.then_some(inside).into_iter().collect()
            }
            Self::For(_, inside) | Self::Card(_, _, inside) => vec![inside],
            Self::If(_, then, other) => vec![then, other],
        }
    }

    fn write(&self, listed: bool, into: &mut String) {
        let all = |pieces: &[Self], listed, into: &mut String| {
            pieces.iter().for_each(|piece| piece.write(listed, into));
        };
        match self {
            Self::For(list, inside) => {
                *into += &format!("for one in list{list} {{\n");
                all(inside, true, into);
                *into += "}\n";
            }
            Self::If(flag, then, other) => {
                *into += ["if flag0 {\n", "if list1.count > 1 {\n", "if flag2 {\n"][*flag];
                all(then, listed, into);
                *into += "} else {\n";
                all(other, listed, into);
                *into += "}\n";
            }
            Self::Card(id, named, inside) => {
                let name = if *named {
                    format!("card{id}")
                } else {
                    String::new()
                };
                *into += &format!("Card {name} {{ title: \"{{word0}} {id}\"; lit: {{flag1}}\n");
                all(inside, listed, into);
                *into += "}\n";
            }
            Self::Node {
                id,
                named,
                kind,
                with,
                inside,
            } => {
                let control = Kind::named(kind).is_some_and(Kind::is_control);
                let name = if *named || control {
                    format!("n{id}")
                } else {
                    String::new()
                };
                let of = |data: &'static str, item: &'static str| if listed { item } else { data };
                let word = [
                    of("{word0}", "{one.label}"),
                    "{word1} {number0}",
                    "still",
                    "{word0} {list0.count}",
                ];
                let text = match *kind {
                    "text" => format!("\"{}\"", word[*with]),
                    "field" if *with < 2 => format!("\"{}\"", word[*with]),
                    "button" | "toggle" if *with > 1 => format!("\"{}\"", word[*with - 2]),
                    _ => String::new(),
                };
                *into += &format!("{kind} {name} {text} {{\n");
                *into += ["style: loud\n", "style: plain\n", "", "show: {flag2}\n"][*with];
                *into += ["flag up: {flag0}\n", "", "opacity: {number1}\n", ""][*with];
                let part = of("{number1}", "{one.part}");
                let on = of("{flag1}", "{one.on}");
                let says = match (*kind, with) {
                    ("toggle", 0) => format!("on: {on}; disabled: {{flag0}}"),
                    ("toggle", 1) => "on: {word1 == \"confirm\"}".to_owned(),
                    ("toggle", 2) => "on: true".to_owned(),
                    ("toggle", _) => "on: {!flag1}".to_owned(),
                    ("button", 1) => "shortcut: back".to_owned(),
                    ("button", 2) => "shortcut: alt".to_owned(),
                    ("button", 3) => "control: next".to_owned(),
                    ("row", 1 | 2) => "watch: \"{word0} {list1.count}\"".to_owned(),
                    ("column", 1 | 2) => format!("watch: {part}"),
                    ("slider", 0 | 1) => format!("value: {part}"),
                    ("slider", 2) => "value: 0.5".to_owned(),
                    ("stepper", 0) => "options: {list1}; choice: {number0}".to_owned(),
                    ("stepper", 1) => "options: [\"{word0}\", \"b\"]; choice: 1".to_owned(),
                    ("stepper", _) => "text: \"{word1}\"".to_owned(),
                    ("dropdown", 0) => "options: {list0}; choice: {number0}".to_owned(),
                    ("dropdown", _) => format!("options: [\"{}\", \"two\"]", word[*with]),
                    ("bar", 0 | 1) => format!("value: {part}; max: {{number0}}; watch: {{flag1}}"),
                    ("bar", _) => format!("value: {part}"),
                    ("image", _) => "source: \"{word0}.png\"".to_owned(),
                    ("prompt", 0) => "control: {word1}".to_owned(),
                    ("prompt", _) => "action: jump".to_owned(),
                    ("scroll", 0) => "at: {number0}; focus: group; highlight: Mark".to_owned(),
                    ("stack", 1) => "focus: group trap wrap".to_owned(),
                    ("field", _) => "hint: \"{word0}\"".to_owned(),
                    _ => String::new(),
                };
                *into += &format!("{says}\n");
                all(inside, listed, into);
                *into += "}\n";
            }
        }
    }
}

/// What code and the player have set. `None` for what's still the file's.
#[derive(Debug, Default)]
struct Set {
    numbers: [Option<f64>; 2],
    flags: [Option<bool>; 3],
    words: [Option<String>; 2],
    lists: [Option<Vec<Item>>; 2],
    /// What the player put in items that are still the file's: by the list, the key and the field.
    items: HashMap<(usize, u64, String), UiValue>,
}

#[derive(Clone, Debug)]
struct Item {
    key: u32,
    label: Option<String>,
    part: f32,
    on: bool,
}

impl Set {
    /// Sets something at random in `ui`, and gives the slot's name.
    fn set(&mut self, chance: &mut Chance, ui: &mut UiInstance) -> String {
        let which = chance.below(9);
        let name = match which {
            0 | 1 => {
                let number = [0.0, 0.25, 1.0, 2.0, -3.0, 17.5][chance.below(6)];
                self.numbers[which] = Some(number);
                format!("number{which}")
            }
            2..5 => {
                self.flags[which - 2] = Some(chance.often(6));
                format!("flag{}", which - 2)
            }
            5 | 6 => {
                self.words[which - 5] = Some(chance.word());
                format!("word{}", which - 5)
            }
            _ => {
                let list = self.lists[which - 7].get_or_insert_default();
                for _ in 0..chance.below(3) {
                    let at = chance.below(list.len() + 1);
                    let key = chance.below(8) as u32;
                    if list.len() > 2 && chance.often(5) {
                        list.remove(at.min(list.len() - 1));
                    } else if list.iter().all(|item| item.key != key) {
                        let item = Item {
                            key,
                            label: None,
                            part: 0.5,
                            on: false,
                        };
                        list.insert(at, item);
                    }
                }
                if chance.often(2) {
                    list.reverse();
                }
                for item in list {
                    if chance.often(7) {
                        continue;
                    }
                    item.label = chance.often(8).then(|| chance.word());
                    item.part = chance.below(5) as f32 / 4.0;
                    item.on = chance.often(5);
                }
                self.items.retain(|(list, ..), _| *list != which - 7);
                format!("list{}", which - 7)
            }
        };
        self.give(ui, Some(&name));
        name
    }

    /// Takes what the player gave a widget, which went into `field` of item `item` of `name`, or
    /// into `name` itself.
    fn heard(&mut self, name: &str, of: Option<(String, u64, usize)>, value: UiValue) {
        let which = name[name.len() - 1..].parse().unwrap_or(0);
        let Some((field, key, item)) = of else {
            match value {
                UiValue::Number(number) => self.numbers[which] = Some(number.into()),
                UiValue::Choice(choice) => self.numbers[which] = Some(choice as f64),
                UiValue::On(on) => self.flags[which] = Some(on),
                UiValue::Text(text) => self.words[which] = Some(text),
            }
            return;
        };
        let Some(items) = &mut self.lists[which] else {
            self.items.insert((which, key, field), value);
            return;
        };
        match value {
            UiValue::Number(part) => items[item].part = part,
            UiValue::On(on) => items[item].on = on,
            UiValue::Text(text) => items[item].label = Some(text),
            UiValue::Choice(_) => panic!("no item has a choice"),
        }
    }

    /// Puts what the player put in the file's own items in those of `ui`, a new one.
    fn give_items(&self, ui: &mut UiState) {
        #[expect(
            clippy::iter_over_hash_type,
            reason = "each item is put in a field of its own"
        )]
        for ((list, key, field), value) in &self.items {
            let name = format!("list{list}");
            let slots = &ui.compiled.template.slots;
            let slot = slots.iter().position(|slot| *slot.name == *name);
            let slot = slot.expect("a list");
            let Holds::List(shape) = &slots[slot].holds else {
                panic!("a list");
            };
            let field = shape.fields.iter().position(|(name, _)| **name == **field);
            let field = field.expect("a field") as u16;
            let slot = slot as u16;
            let items = 0..ui.model.len(slot);
            let mut items = items.filter(|item| ui.model.key(slot, *item) == Key::Number(*key));
            if let Some(item) = items.next() {
                ui.model.write(slot, Some((field, item)), value.into());
            }
        }
    }

    /// Sets `only` in `ui` as it was last set, or everything that was.
    fn give(&self, ui: &mut UiInstance, only: Option<&str>) {
        let due = |name: &str| only.is_none_or(|only| only == name);
        for (at, number) in self.numbers.iter().enumerate() {
            let name = format!("number{at}");
            number
                .filter(|_| due(&name))
                .inspect(|number| ui.set(&name, *number));
        }
        for (at, flag) in self.flags.iter().enumerate() {
            let name = format!("flag{at}");
            flag.filter(|_| due(&name))
                .inspect(|flag| ui.set(&name, *flag));
        }
        for (at, word) in self.words.iter().enumerate() {
            let name = format!("word{at}");
            word.as_ref()
                .filter(|_| due(&name))
                .inspect(|word| ui.set(&name, *word));
        }
        for (at, list) in self.lists.iter().enumerate() {
            let name = format!("list{at}");
            let Some(items) = list.as_ref().filter(|_| due(&name)) else {
                continue;
            };
            let mut list = ui.list(&name);
            for item in items {
                let writer = list
                    .item(item.key)
                    .set("part", item.part)
                    .set("on", item.on);
                if let Some(label) = &item.label {
                    writer.set("label", label);
                }
            }
        }
    }
}

/// The whole file: `pieces` after the data, whose defaults differ by `seed`.
fn file(pieces: &[Piece], seed: usize) -> String {
    let mut text = format!(
        r#"data {{
            number0: {seed}; number1: 0.{seed}; flag0: {}; flag1: true; flag2: true
            word0: "w{seed}"; word1: "confirm"
            list0: [ {{ key: 1, label: "one{seed}", part: 0.5, on: true }}, {{ key: 2, label: "two" }} ]
            list1: {} [ {{ key: 3, label: "three", part: 0, on: false }} ]
        }}
        style plain {{ leave {{ opacity: 0 }} }}
        style loud {{ text.case: upper; transition: ease 0.2; transition.place: spring 20
            up {{ text.case: lower; offset: 9 0 }}; focus {{ scale: 1.2 }}
            enter {{ offset: 0 9 }}; leave {{ opacity: 0 }} }}
        component Mark() {{ stack {{ text "mark" }} }}
        component Card(title, lit = false) {{
            column {{ style: plain; text "{{title}}"; flag up: {{lit}}; slot }}
        }}
        "#,
        seed.is_multiple_of(2),
        if seed > 1 { "empty" } else { "" },
    );
    pieces
        .iter()
        .for_each(|piece| piece.write(false, &mut text));
    text
}

/// The list of pieces at random in `pieces`, and whether it's in a `for`.
fn somewhere<'a>(
    pieces: &'a mut Vec<Piece>,
    chance: &mut Chance,
    listed: bool,
) -> (&'a mut Vec<Piece>, bool) {
    let deeper = pieces.iter_mut().position(|piece| {
        let holds = !piece.insides().is_empty();
        holds && chance.often(4)
    });
    let Some(at) = deeper else {
        return (pieces, listed);
    };
    let listed = listed || matches!(pieces[at], Piece::For(..));
    let mut insides = pieces[at].insides();
    let which = chance.below(insides.len());
    somewhere(insides.swap_remove(which), chance, listed)
}

/// Adds, removes, renames, moves or changes a piece of the file.
fn edit(pieces: &mut Vec<Piece>, chance: &mut Chance, ids: &mut u32) {
    let (here, listed) = somewhere(pieces, chance, false);
    let at = chance.below(here.len());
    match chance.below(6) {
        0 if !here.is_empty() => drop(here.remove(at)),
        1 if here.len() > 1 => {
            let other = chance.below(here.len());
            here.swap(at, other);
        }
        2 if !here.is_empty() => match &mut here[at] {
            Piece::Node { id, .. } | Piece::Card(id, ..) => {
                *ids += 1;
                *id = *ids;
            }
            Piece::For(list, _) => *list = 1 - *list,
            Piece::If(flag, ..) => *flag = (*flag + 1) % 3,
        },
        3 if !here.is_empty() => {
            if let Piece::Node { kind, with, .. } = &mut here[at] {
                // Another kind that holds what it holds, or other properties.
                let like = KINDS
                    .iter()
                    .position(|known| known == kind)
                    .unwrap_or_default();
                match chance.often(5) {
                    true if like < 8 => *kind = KINDS[chance.below(8)],
                    _ => *with = chance.below(4),
                }
            }
        }
        _ => here.insert(at, Piece::new(chance, ids, 1, listed)),
    }
}

/// What a node had before a frame.
struct Had {
    kind: Kind,
    name: Option<Arc<str>>,
    glide: f32,
    value: Option<Widget>,
    typed: Option<String>,
}

/// Where a node is by names alone, if it and all above it have one.
fn path(tree: &Tree, at: u32) -> Option<String> {
    let node = &tree.nodes[at as usize];
    let name = node.name.as_deref()?;
    match node.parent {
        Some(parent) => Some(format!("{}/{name}", path(tree, parent)?)),
        None => Some(name.to_owned()),
    }
}

/// The value that the player can change, if `widget` has one.
fn own(widget: &Widget) -> Option<Widget> {
    match widget {
        Widget::Slider { .. } | Widget::Toggle { .. } | Widget::Choice { .. } => {
            Some(widget.clone())
        }
        _ => None,
    }
}

/// Whether `now` shows the value that `expected` does. An option past the last is the last.
fn same(now: &Widget, expected: &Widget) -> bool {
    match (now, expected) {
        (
            Widget::Choice {
                options,
                choice: now,
            },
            Widget::Choice { choice, .. },
        ) => {
            let last = (options.end - options.start).checked_sub(1);
            *now == last.map_or(*choice, |last| last.min(*choice))
        }
        (now, expected) => now == expected,
    }
}

fn typed(tree: &Tree, at: usize) -> Option<String> {
    let node = tree.nodes.get(at)?;
    let from = node
        .parent
        .and_then(|own| tree.nodes[own as usize].parent)?;
    let field = tree.nodes[from as usize].kind == Kind::Field;
    let label = node.role == Role::Part(Part::Label, 0);
    (label && field).then(|| text_of(tree, node).to_owned())
}

struct Run {
    bench: Bench,
    chance: Chance,
    set: Set,
    /// The bound widgets that the player changed, by identity, and the slots set since. `None` for
    /// one whose value the data took.
    players: HashMap<u64, Option<HashSet<String>>>,
    marks: f32,
}

impl Run {
    /// The slots that the value of node `at` reads, if it's bound.
    fn slots(&self, at: usize) -> Option<HashSet<String>> {
        let ui = &self.bench.ui.0;
        let template = &ui.compiled.template;
        let value = template.bound_value(template.node(ui.tree.nodes[at].from))?;
        let reader = Reader {
            template,
            model: &ui.model,
        };
        let mut slots = HashSet::new();
        reader.each(value, None, &mut |slot, _| {
            slots.insert(template.slots[slot as usize].name.to_string());
        });
        Some(slots)
    }

    /// Has the player change a widget, type, or point at things.
    fn input(&mut self) {
        for _ in 0..self.chance.below(4) {
            let (ui, chance) = (&mut self.bench.ui.0, &mut self.chance);
            let at = chance.below(ui.tree.nodes.len());
            if typed(&ui.tree, at).is_some() {
                let mut word = String::new();
                cased(&chance.word(), ui.tree.boxes[at].case, &mut word);
                put_text(ui, at as u32, &word);
                let field = ui.tree.nodes[at].control.expect("a field");
                touched(ui, field);
                self.hear(field as usize);
                continue;
            }
            let Some(node) = ui.tree.nodes.get_mut(at) else {
                return;
            };
            match &mut node.widget {
                Widget::Slider { value, .. } => *value = chance.below(9) as f32 / 8.0,
                Widget::Toggle { on } => *on = !*on,
                Widget::Choice { options, choice } => {
                    let count = options.end - options.start;
                    *choice = chance.below(if count == 0 { 3 } else { count as usize }) as u32;
                }
                _ => continue,
            }
            let (ident, kind, node) = (node.ident, node.kind, at as u32);
            touched(ui, node);
            match chance.below(6) {
                0 => ui.focus = Some(node),
                1 => ui.hover = Some(node),
                2 => {
                    let by = HeldBy::Pointer;
                    ui.held = Some(Held { node, by });
                }
                3 => ui.held = None,
                4 if kind == Kind::Dropdown => {
                    let (lit, held) = (1, false);
                    ui.open = Some(Open { node, lit, held });
                    ui.stale = true;
                }
                _ => ui.stale |= ui.open.take().is_some(),
            }
            let slots = self.slots(at).map(|_| HashSet::new());
            match self.hear(at) {
                true => drop(self.players.insert(ident, None)),
                false => drop(slots.map(|slots| self.players.insert(ident, Some(slots)))),
            }
        }
    }

    /// Notes where the player's value of widget `at` went. False if the data didn't take it.
    fn hear(&mut self, at: usize) -> bool {
        let ui = &self.bench.ui.0;
        let template = &ui.compiled.template;
        let node = &ui.tree.nodes[at];
        let Some(Written { slot, field, not }) = template.written(template.node(node.from)) else {
            return false;
        };
        let name = template.slots[slot as usize].name.to_string();
        let of = field.map(|field| {
            let Holds::List(list) = &template.slots[slot as usize].holds else {
                panic!("a list");
            };
            let item = node.item.expect("an item");
            let Key::Number(key) = ui.model.key(slot, item) else {
                panic!("a number");
            };
            (
                list.fields[field as usize].0.to_string(),
                key,
                item as usize,
            )
        });
        let value = match ui.value_of(at as u32).expect("a value") {
            UiValue::On(on) => UiValue::On(on != not),
            value => value,
        };
        self.set.heard(&name, of, value);
        for slots in self.players.values_mut().flatten() {
            slots.insert(name.clone());
        }
        true
    }

    fn data(&mut self) {
        for _ in 0..self.chance.below(5) {
            let name = self.set.set(&mut self.chance, &mut self.bench.ui);
            for slots in self.players.values_mut().flatten() {
                slots.insert(name.clone());
            }
        }
    }

    /// Gives each node a mark of its own, and says what each had.
    fn note(&mut self) -> (HashMap<u64, Had>, HashSet<String>) {
        let tree = &mut self.bench.ui.0.tree;
        let mut had = HashMap::new();
        for at in 0..tree.nodes.len() {
            self.marks += 1.0;
            tree.glide[at].x = self.marks;
            let node = &tree.nodes[at];
            let before = Had {
                kind: node.kind,
                name: node.name.clone(),
                glide: self.marks,
                value: own(&node.widget),
                typed: typed(tree, at),
            };
            had.insert(node.ident, before);
        }
        let paths = (0..tree.nodes.len() as u32).filter_map(|at| path(tree, at));
        (had, paths.collect())
    }

    /// Holds the tree to one made anew, and each node to what it had.
    fn compare(&mut self, had: &HashMap<u64, Had>, paths: &HashSet<String>) {
        let bench = &mut self.bench;
        let mut fresh = UiInstance::new(&bench.library, bench.file, "fresh");
        self.set.give(&mut fresh, None);
        self.set.give_items(&mut fresh.0);
        follow(&mut fresh.0, &bench.library, &mut bench.host, bench.ambient);
        let (ui, fresh) = (&self.bench.ui.0, &fresh.0.tree);
        let tree = &ui.tree;
        let popup = popup(tree).unwrap_or(tree.nodes.len() as u32) as usize;
        assert_eq!(popup, fresh.nodes.len());
        let (mut players, mut turned) = (HashMap::new(), Vec::new());
        for at in 0..popup {
            let (node, new) = (&tree.nodes[at], &fresh.nodes[at]);
            let why = facts(tree, at);
            let had = had.get(&node.ident);
            assert_eq!(
                had.is_some(),
                node.life == Life::Alive || tree.glide[at].x > 0.0
            );
            assert_eq!(tree.glide[at].x, had.map_or(0.0, |had| had.glide), "{why}");
            if let Some(path) = path(tree, at as u32) {
                assert_eq!(had.is_some(), paths.contains(&path), "{path}");
            }
            let before = had.filter(|had| {
                assert_eq!(had.name, node.name, "{why}");
                had.kind == node.kind
            });
            let bound = self.slots(at);
            let held = ui.held.map(|held| held.node) == Some(at as u32);
            let set = self.players.get(&node.ident).zip(bound.as_ref());
            let players_still = set.is_some_and(|(set, slots)| {
                held || set.as_ref().is_some_and(|set| set.is_disjoint(slots))
            });
            let value = before.and_then(|had| had.value.as_ref());
            let expected = match value {
                Some(value) if bound.is_none() || players_still => value,
                _ => &new.widget,
            };
            if own(&node.widget).is_some() {
                assert!(same(&node.widget, expected), "{expected:?}: {why}");
                let on = node.widget == Widget::Toggle { on: true };
                assert_eq!(node.states.has(States::ON), on);
            }
            if let Some((set, _)) = set.filter(|_| players_still && value.is_some()) {
                players.insert(node.ident, set.clone());
            }
            let template = &ui.compiled.template;
            let own = template.bound_value(template.node(node.from)).is_none();
            match typed(tree, at).filter(|_| own) {
                Some(typed) => {
                    let before = had.and_then(|had| had.typed.clone());
                    let before = before.unwrap_or_else(|| text_of(fresh, new).to_owned());
                    let mut text = String::new();
                    cased(&before, tree.boxes[at].case, &mut text);
                    assert_eq!(typed, text, "{why}");
                }
                None if matches!(node.role, Role::Part(Part::Value, _)) => {
                    let mut raw = String::new();
                    let reader = Reader {
                        template: &ui.compiled.template,
                        model: &ui.model,
                    };
                    assert!(reader.says(tree, at as u32, &mut raw));
                    let mut text = String::new();
                    cased(&raw, tree.boxes[at].case, &mut text);
                    assert_eq!(text_of(tree, node), text, "{why}");
                }
                None => assert_eq!(text_of(tree, node), text_of(fresh, new), "{why}"),
            }
            let data = |node: &Node| {
                let states = node.states.0 & !(States::ON.0);
                let kind = (node.ident, node.kind, node.role, node.from, node.style);
                let place = (node.parent, node.end, node.item, node.name.clone());
                (kind, place, states, node.visible, node.shows, node.disabled)
            };
            assert_eq!(data(node), data(new), "{why}");
            if node.states != new.states {
                turned.push(at);
                continue;
            }
            assert_eq!(tree.target[at], fresh.target[at], "{why}");
            assert_eq!(tree.boxes[at], fresh.boxes[at], "{why}");
        }
        self.players = players;
        self.styled_anew(&turned);
    }

    /// Holds nodes `turned`, of toggles the player turned and code didn't, to what their styles
    /// give as they are.
    fn styled_anew(&mut self, turned: &[usize]) {
        let ui = &mut self.bench.ui.0;
        let (target, boxes) = (ui.tree.target.clone(), ui.tree.boxes.clone());
        for &at in turned {
            let control = ui.tree.nodes[at].control.map_or(at, |at| at as usize);
            let on = ui.tree.nodes[control].widget == Widget::Toggle { on: true };
            let node = &mut ui.tree.nodes[at];
            assert_eq!(node.states.has(States::ON), on);
            node.dirty |= Dirty::STYLE;
        }
        let model = std::mem::take(&mut ui.model);
        ui.style_all(&model);
        ui.model = model;
        assert_eq!(ui.tree.target, target);
        assert_eq!(ui.tree.boxes, boxes);
    }
}

#[test]
fn chance_finds_no_tree_that_s_wrong() {
    for seed in 1..=SEEDS {
        let mut chance = Chance(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut ids = 0;
        let mut pieces: Vec<Piece> = (0..5)
            .map(|_| Piece::new(&mut chance, &mut ids, 0, false))
            .collect();
        let mut run = Run {
            bench: Bench::new(&file(&pieces, 0)),
            chance,
            set: Set::default(),
            players: HashMap::new(),
            marks: 0.0,
        };
        for _ in 0..FRAMES {
            let first = run.chance.often(5);
            if first {
                run.data();
            }
            run.input();
            if !first {
                run.data();
            }
            if run.chance.often(4) {
                edit(&mut pieces, &mut run.chance, &mut ids);
                let defaults = run.chance.below(4);
                run.bench.load(&file(&pieces, defaults));
            }
            let (had, paths) = run.note();
            run.bench.follow();
            check(&run.bench.ui.0);
            run.compare(&had, &paths);
            if run.chance.often(8) {
                run.bench.land();
            }
            let ui = &mut run.bench.ui.0;
            for departure in &mut ui.departures {
                departure.done = run.chance.often(4);
            }
            sweep(ui);
            // What a frame ends with, so the next departures know where things were.
            layout::settle(&mut ui.tree, 1.0);
            layout::settle(&mut ui.leaving, 1.0);
            check(ui);
        }
    }
}

/// Holds each widget that writes its data to show it: all but the one the pointer holds.
fn follows_data(ui: &UiState) {
    let reader = Reader {
        template: &ui.compiled.template,
        model: &ui.model,
    };
    for (at, node) in ui.tree.nodes.iter().enumerate() {
        let from = reader.template.node(node.from);
        let held = ui.held.is_some_and(|held| held.node as usize == at);
        if node.role != Role::Written || held || reader.template.written(from).is_none() {
            continue;
        }
        let options = match &node.widget {
            Widget::Choice { options, .. } => options.clone(),
            _ => 0..0,
        };
        let (mut host, mut text) = (Host::default(), String::new());
        let data = reader.widget(from, node.item, options, None, &mut host, &mut text);
        if own(&node.widget).is_some() {
            assert_eq!(node.widget, data, "{}", facts(&ui.tree, at));
        } else {
            let inside = at + 1..node.end as usize;
            let label = inside.into_iter().find(|&at| typed(&ui.tree, at).is_some());
            let label = label.expect("what's typed");
            let (mut raw, mut says) = (String::new(), String::new());
            assert!(reader.says(&ui.tree, label as u32, &mut raw));
            cased(&raw, ui.tree.boxes[label].case, &mut says);
            assert_eq!(typed(&ui.tree, label), Some(says));
        }
    }
}

/// Random files, data and input through whole frames: updated, painted and asked about.
#[test]
fn chance_breaks_no_whole_frame() {
    use crate::{By, Edit, Input, Mods, Way};
    for seed in 1..=100_u64 {
        let mut chance = Chance(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut ids = 0;
        let mut pieces: Vec<Piece> = (0..5)
            .map(|_| Piece::new(&mut chance, &mut ids, 0, false))
            .collect();
        let mut library = crate::testing::library(&file(&pieces, 0));
        let id = library.file("test.ui").expect("loaded");
        let mut ui = UiInstance::new(&library, id, "trial");
        let mut set = Set::default();
        let mut host = Host::default();
        let mut paint = crate::Paint::default();
        for _ in 0..60 {
            for _ in 0..chance.below(4) {
                set.set(&mut chance, &mut ui);
            }
            if chance.often(2) {
                edit(&mut pieces, &mut chance, &mut ids);
                let text = file(&pieces, chance.below(4));
                library.load("test.ui", &text, &mut NoFiles).expect("good");
            }
            if chance.often(1) {
                ui.show(chance.often(6));
            }
            let word = chance.word();
            frame(&library, &mut host, |frame| {
                frame.ambient.reduce_motion = seed % 5 == 0;
                for _ in 0..chance.below(5) {
                    let way = [Way::Left, Way::Right, Way::Up, Way::Down][chance.below(4)];
                    let down = chance.often(5);
                    let input = match chance.below(14) {
                        0 | 1 => Input::Move {
                            way,
                            repeat: chance.often(3),
                        },
                        2 => Input::Stop(way),
                        3 | 4 => Input::Confirm { down, by: By::Key },
                        5 => Input::Back,
                        6 => Input::Tab { back: down },
                        7 => Input::Page(40.0),
                        8 => Input::Pointer(Some(Vec2::new(
                            chance.below(1920) as f32,
                            chance.below(1080) as f32,
                        ))),
                        9 => Input::Click { down },
                        10 => Input::Wheel(Vec2::new(0.0, chance.below(90) as f32 - 45.0)),
                        11 => Input::Typed(&word),
                        12 => Input::Alt,
                        _ => Input::Edit(
                            [
                                Edit::Left,
                                Edit::Right,
                                Edit::Home,
                                Edit::End,
                                Edit::Backspace,
                                Edit::Delete,
                                Edit::All,
                                Edit::Cut,
                            ][chance.below(8)],
                            Mods { shift: down },
                        ),
                    };
                    ui.input(frame, input);
                    if chance.often(3) {
                        // As if the pointer went to a control.
                        let count = ui.0.tree.nodes.len();
                        if let Some(rect) = ui.0.tree.rects.get(chance.below(count)).copied() {
                            ui.input(frame, Input::Pointer(Some(rect.middle())));
                        }
                    }
                    if chance.often(2) {
                        set.set(&mut chance, &mut ui);
                    }
                }
                ui.update(frame, 1.0 / 30.0);
            });
            // A frame in which nothing moved left all where it was.
            let places = |tree: &Tree| {
                let moved = (tree.rects.clone(), tree.clips.clone());
                (moved, tree.scales.clone(), tree.opacities.clone())
            };
            let tree = &mut ui.0.tree;
            let before = places(tree);
            layout::settle(tree, 1.0);
            assert_eq!(places(tree), before);
            paint.clear();
            ui.paint(&mut paint);
            check(&ui.0);
            follows_data(&ui.0);
            let names: Vec<_> =
                ui.0.tree
                    .nodes
                    .iter()
                    .filter_map(|node| node.name.clone())
                    .collect();
            for name in names {
                let _ = ui.value(&name);
                let _ = ui.rect(&name);
            }
        }
    }
}
