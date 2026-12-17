//! What a node's braces say: the properties each kind takes, and what they mean.

use std::collections::HashMap;
use std::sync::Arc;

use super::super::{Const, Does, Expr, ExprId, Group, Holds, Options, Step, Type};
use super::{Along, Env, Kin, Spot, Top, Weaver};
use crate::ast::{self, Assign, Item, Said, What, Word};
use crate::codes;
use crate::diag::{Diags, brief, suggest};
use crate::elsewhere;
use crate::host::Control;
use crate::node::{Fit, Follows, Kind, Size, mix};
use crate::style::{self, StyleId};
use crate::syntax::capital;
use crate::value::{self, FLAGS, Hole, Lit, MOST_UNITS, Parts, Prop, Refusal, Set, Value};

/// A stepper's or a drop-down's most options, and a text field's most characters.
const MOST_OPTIONS: usize = 256;
const MOST_TYPED: f32 = 4096.0;

/// A property that says what a node is or does, which no style has.
struct Behavior {
    name: &'static str,
    /// The kinds that take it, as a message says them.
    on: &'static str,
    takes: fn(Kind) -> bool,
}

const fn behavior(name: &'static str, on: &'static str, takes: fn(Kind) -> bool) -> Behavior {
    Behavior { name, on, takes }
}

const BEHAVIORS: &[Behavior] = &[
    behavior("style", "any node", |_| true),
    behavior("show", "any node", |_| true),
    behavior("keep_room", "any node", |_| true),
    behavior("watch", "any node", |_| true),
    behavior("shortcut", "a `button`", |kind| kind == Kind::Button),
    behavior("disabled", "a button or a widget", Kind::is_control),
    behavior("selected", "a button or a widget", Kind::is_control),
    behavior("parts", "a button or a widget", Kind::is_control),
    behavior("focus", "a container", Kind::is_container),
    behavior("highlight", "a container", Kind::is_container),
    behavior("stagger", "a container", Kind::is_container),
    behavior("fade", "a `scroll`", |kind| kind == Kind::Scroll),
    behavior("at", "a `scroll`", |kind| kind == Kind::Scroll),
    behavior("axis", "a `scroll`", |kind| kind == Kind::Scroll),
    behavior("value", "a `slider` or a `bar`", valued),
    behavior("min", "a `slider`", |kind| kind == Kind::Slider),
    behavior("max", "a `slider` or a `bar`", valued),
    behavior("step", "a `slider`", |kind| kind == Kind::Slider),
    behavior("adjust", "a `slider`", |kind| kind == Kind::Slider),
    behavior("on", "a `toggle`", |kind| kind == Kind::Toggle),
    behavior("options", "a `stepper` or a `dropdown`", chooses),
    behavior("choice", "a `stepper` or a `dropdown`", chooses),
    behavior("text", "a `stepper` or a `dropdown`", chooses),
    behavior("hint", "a `field`", |kind| kind == Kind::Field),
    behavior("most", "a `field`", |kind| kind == Kind::Field),
    behavior("source", "an `image`", |kind| kind == Kind::Image),
    behavior("fit", "an `image`", |kind| kind == Kind::Image),
    behavior("mask", "an `image`", |kind| kind == Kind::Image),
    behavior("wrap", "a `text`", |kind| kind == Kind::Text),
    behavior("lines", "a `text`", |kind| kind == Kind::Text),
    behavior("control", "a `prompt` or a `button`", |kind| {
        matches!(kind, Kind::Prompt | Kind::Button)
    }),
    behavior("action", "a `prompt`", |kind| kind == Kind::Prompt),
];

fn valued(kind: Kind) -> bool {
    matches!(kind, Kind::Slider | Kind::Bar)
}

fn chooses(kind: Kind) -> bool {
    matches!(kind, Kind::Stepper | Kind::Dropdown)
}

fn find_behavior(name: &str) -> Option<&'static Behavior> {
    BEHAVIORS.iter().find(|behavior| behavior.name == name)
}

/// Whether some node takes a property `name` that no style has.
pub(crate) fn behaves(name: &str) -> bool {
    find_behavior(name).is_some()
}

impl<'a> Weaver<'a> {
    /// The string after a node's name: a text's, or what a control says.
    pub(super) fn own_text(
        &mut self,
        kind: Kind,
        node: &ast::Node,
        text: &ast::Part,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<ExprId> {
        if kind != Kind::Text && !kind.is_control() {
            let message = match kind {
                Kind::Image => {
                    "an image's file is its `source`: `image { source: \"…\" }`".to_owned()
                }
                Kind::Prompt => "a prompt is for a `control` or an `action`".to_owned(),
                _ => format!(
                    "a `{}` has no text of its own: put a `text` by it",
                    node.kind.text
                ),
            };
            let source = self.source(env.file);
            diags.add(source, text.span, codes::UI_BAD_PROPERTY, message);
            return None;
        }
        match &text.what {
            What::Said(said) => match said.as_slice() {
                [Said::Text(text)] => Some(self.constant(Const::Text(text.clone()))),
                _ => match self.reading(text, env, diags)? {
                    Lit::Read { expr, .. } => Some(expr),
                    _ => None,
                },
            },
            _ => None,
        }
    }

    /// Gives a spacer its size along its parent: what it says, or a share of what's spare.
    pub(super) fn spacer(
        &mut self,
        node: &ast::Node,
        along: Along,
        draft: &mut Draft<'_>,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) {
        let mut size = Value::Size {
            size: Size::Fill(1.0),
            ems: false,
        };
        if let Some(room) = &node.room
            && let Some(flat) = self.flat(std::slice::from_ref(room), env, diags)
        {
            let source = self.source(env.file);
            match value::read(Prop::Gap, &flat, source, &mut self.styles.names) {
                Ok((Value::Numbers { n, ems }, _)) => {
                    size = Value::Size {
                        size: Size::Fixed(n[0]),
                        ems: ems != 0,
                    };
                }
                Ok(_) => {}
                Err(refusal) => {
                    let message = refusal.message.replacen("`gap`", "`spacer`", 1);
                    let refusal = Refusal { message, ..refusal };
                    self.refuse(refusal, &flat, env, diags);
                }
            }
        }
        for (prop, other) in [(Prop::Width, Along::Down), (Prop::Height, Along::Across)] {
            if along != other {
                draft.sets.push(Set { prop, value: size });
            }
        }
    }

    pub(super) fn flags(&mut self, node: &ast::Node, env: &Env<'_, 'a>, diags: &mut Diags) {
        let mut seen = HashMap::new();
        for flag in &node.flags {
            if diags.full() {
                break;
            }
            let source = self.source(env.file);
            let name = &flag.name;
            if let Some(first) = seen.insert(&*name.text, name.span) {
                style::written_twice(&name.text, name.span, first, source, diags);
                continue;
            }
            let state = self.styles.flag(&name.text);
            let Some(flat) = self.flat(&flag.value, env, diags) else {
                continue;
            };
            match self.one_of(&name.text, &flat, Type::Flag, env) {
                Ok(expr) => self.out.flags.extend(state.map(|state| (state, expr))),
                Err(refusal) => self.refuse(refusal, &flat, env, diags),
            }
        }
    }

    /// Reads what every kind may have, into `draft`, and checks that `kind` takes the rest.
    pub(super) fn props(
        &mut self,
        kind: Kind,
        node: &'a ast::Node,
        draft: &mut Draft<'a>,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) {
        let source = self.source(env.file);
        let mut seen = HashMap::new();
        for assign in &node.props {
            if diags.full() {
                break;
            }
            let name = &assign.name;
            let text = &*name.text;
            if let Some(first) = seen.insert(text, name.span) {
                style::written_twice(text, name.span, first, source, diags);
                continue;
            }
            // A text's `reveal` counts characters. A panel's is a share of its width.
            let reveals = text == "reveal" && kind == Kind::Text;
            if let Some(prop) = Prop::named(text).filter(|_| !reveals) {
                if let Some(why) = refuses(kind, prop) {
                    diags.add(source, name.span, codes::UI_BAD_PROPERTY, why);
                    continue;
                }
                let Some(flat) = self.flat(&assign.value, env, diags) else {
                    continue;
                };
                let known = self.known(&flat, false);
                match value::read(prop, &known, source, &mut self.styles.names) {
                    Ok((value, holes)) => {
                        let set = Set { prop, value };
                        match holes.is_empty() {
                            true => draft.sets.push(set),
                            false => draft.bound.push((set, holes)),
                        }
                    }
                    Err(refusal) => self.refuse(refusal, &flat, env, diags),
                }
                continue;
            }
            let takes = find_behavior(text).map_or(reveals, |behavior| (behavior.takes)(kind));
            if !takes {
                self.no_property(kind, node, assign, env, diags);
                continue;
            }
            match text {
                "style" => draft.style = self.style(assign, env, diags),
                "show" => draft.show = self.one(assign, Type::Flag, env, diags),
                "disabled" => draft.disabled = self.one(assign, Type::Flag, env, diags),
                "selected" => draft.selected = self.one(assign, Type::Flag, env, diags),
                "keep_room" => {
                    draft.keeps_room = self.literal_flag(assign, env, diags).unwrap_or_default();
                }
                "watch" => draft.watch = self.watch(assign, env, diags),
                "shortcut" => {
                    let takes = "`alt`, `back`, `next` or `previous`, the control that presses it \
                                 from anywhere";
                    let controls = [
                        ("alt", Control::Alt),
                        ("back", Control::Back),
                        ("next", Control::Next),
                        ("previous", Control::Previous),
                    ];
                    let shortcut = self.choice(assign, takes, &controls, env, diags);
                    draft.shortcut = draft.shortcut.or(shortcut);
                    self.out.shortcuts |= draft.shortcut.is_some();
                }
                "control" if kind == Kind::Button => {
                    let control = self.pressed_for(assign, env, diags);
                    draft.shortcut = control.or(draft.shortcut);
                    draft.stands = control.is_some();
                }
                "parts" => {
                    let takes = "`first` or `last`: where its own parts go among its children";
                    let sides = [("first", true), ("last", false)];
                    let first = self.choice(assign, takes, &sides, env, diags);
                    draft.parts_first = first.unwrap_or_default();
                }
                "axis" => {
                    let sides = [("across", true), ("down", false)];
                    draft.axis = self.choice(assign, "`across` or `down`", &sides, env, diags);
                }
                "stagger" => {
                    let takes = "the seconds between its children's `enter`s";
                    let seconds = self.literal_number(assign, takes, (0.0, 10.0), env, diags);
                    draft.stagger = seconds.unwrap_or_default();
                }
                "focus" => draft.group = self.group(assign, env, diags),
                "highlight" => draft.highlight = Some(assign),
                // The kind's own, which `does` reads.
                _ => {}
            }
        }
    }

    /// Refuses property `name`, which `kind` doesn't take, and says what does or what's like it.
    pub(super) fn no_property(
        &mut self,
        kind: Kind,
        node: &ast::Node,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) {
        let source = self.source(env.file);
        let name = &assign.name;
        let (text, called) = (&*name.text, kind.name());
        let whole = assign.value.first().zip(assign.value.last());
        let whole = whole.map_or(name.span, |(first, last)| first.span.to(last.span));
        let given = brief(source.slice(whole));
        let message = if text.starts_with("transition") || text.starts_with("sound.") {
            let style = node.props.iter().find(|prop| &*prop.name.text == "style");
            let base = style.map_or(called, |style| source.slice(style.place()));
            let base = match self.linked.scopes[env.file].styles.contains_key(base) {
                true => format!(": {base}"),
                false => String::new(),
            };
            format!(
                "`{0}` goes in a style, not on a node: `style mine{base} {{ {0}: {given} }}`, then \
                 `style: mine` here",
                brief(text)
            )
        } else if text == "text" && (kind == Kind::Text || kind.is_control()) {
            let own = node.name.as_ref().map(|name| format!(" {}", name.text));
            let own = own.unwrap_or_default();
            format!("a {called}'s string follows its name: `{called}{own} {given}`")
        } else if text == "min" && kind == Kind::Bar {
            "a bar is empty at 0, and full at its `max`".to_owned()
        } else if let Some(hint) = elsewhere::property(text) {
            format!("no property is named `{}`: {hint}", brief(text))
        } else if let Some(Behavior { on, .. }) = find_behavior(text) {
            format!("`{text}` goes on {on}, not on a `{called}`")
        } else {
            let props = Prop::ALL.iter().copied();
            let props = props.filter(|prop| refuses(kind, *prop).is_none());
            let behaviors = BEHAVIORS.iter().filter(|behavior| (behavior.takes)(kind));
            let names = (props.map(Prop::name)).chain(behaviors.map(|behavior| behavior.name));
            let near = match suggest(text, names) {
                near if near.is_empty() && self.tests(assign, env) => {
                    format!(
                        ". A state of the node's own is a flag: `flag {}: {given}`",
                        brief(text)
                    )
                }
                near => near,
            };
            format!("a `{called}` has no property `{}`{near}", brief(text))
        };
        diags.add(source, name.span, codes::UI_BAD_PROPERTY, message);
    }

    /// The data that a `watch` names. A string that reads several watches them all.
    fn watch(&mut self, assign: &Assign, env: &Env<'_, 'a>, diags: &mut Diags) -> Option<ExprId> {
        let flat = self.flat(&assign.value, env, diags)?;
        let takes = "data to run its `pulse change` by, such as `{health}`";
        let mut parts = Parts::new("watch", takes, self.source(env.file), &flat);
        let read = parts.any().and_then(|part| match part.lit {
            Lit::Read {
                expr,
                ty,
                alpha: 1.0,
            } if !matches!(ty, Type::List(_)) => Ok(expr),
            _ => Err(parts.refuse(Some(part))),
        });
        match read.and_then(|read| parts.end().map(|_| read)) {
            Ok(read) => Some(read),
            Err(refusal) => {
                self.refuse(refusal, &flat, env, diags);
                None
            }
        }
    }

    /// Whether `assign` gives a flag or a test that the data has.
    fn tests(&mut self, assign: &Assign, env: &Env<'_, 'a>) -> bool {
        match assign.value.as_slice() {
            [
                ast::Part {
                    what: What::Bound(bound, _),
                    ..
                },
            ] => {
                let given = self.bound(bound, env, &mut Diags::default());
                given.is_some_and(|given| given.ty == Type::Flag)
            }
            _ => false,
        }
    }

    pub(super) fn style(
        &mut self,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<StyleId> {
        let takes = "a style's name. To change how a node looks with data, give it a `flag`";
        let name = self.word(assign, takes, env, diags)?;
        let flat = self.flat(&assign.value, env, diags)?;
        let home = match flat.first().map(|flat| &flat.lit) {
            Some(Lit::Read { expr, .. }) => self.homes.get(expr).copied(),
            _ => None,
        };
        let home = home.unwrap_or(env.file);
        let found = self.styles.find(home, &name, diags);
        if found.is_none() {
            let names = self.linked.scopes[home].styles.keys().copied();
            let mut names: Vec<_> = names.collect();
            names.sort_unstable();
            let refusal = Refusal {
                span: assign.place(),
                code: codes::UI_NO_STYLE,
                message: format!(
                    "no style is named `{}`{}",
                    brief(&name),
                    suggest(&name, names)
                ),
            };
            self.refuse(refusal, &flat, env, diags);
        }
        found
    }

    /// The one word that `assign` gives. `None`, reported, if it's anything else.
    pub(super) fn word(
        &mut self,
        assign: &Assign,
        takes: &str,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Arc<str>> {
        let flat = self.flat(&assign.value, env, diags)?;
        let (source, known) = (self.source(env.file), self.known(&flat, false));
        let mut parts = Parts::new(&assign.name.text, takes, source, &known);
        let word = parts.any().and_then(|part| match &part.lit {
            Lit::Word(word) => Ok(word.clone()),
            _ => Err(parts.refuse(Some(part))),
        });
        match word.and_then(|word| parts.end().map(|_| word)) {
            Ok(word) => Some(word),
            Err(refusal) => {
                let code = codes::UI_BAD_VALUE;
                self.refuse(Refusal { code, ..refusal }, &flat, env, diags);
                None
            }
        }
    }

    /// The one of `choices` that `assign` gives, written out.
    pub(super) fn choice<T: Copy>(
        &mut self,
        assign: &Assign,
        takes: &str,
        choices: &[(&str, T)],
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<T> {
        let flat = self.flat(&assign.value, env, diags)?;
        let (source, known) = (self.source(env.file), self.known(&flat, false));
        let mut parts = Parts::new(&assign.name.text, takes, source, &known);
        let choice = parts.choice(choices);
        match choice.and_then(|choice| parts.end().map(|_| choice)) {
            Ok(choice) => Some(choice),
            Err(refusal) => {
                self.refuse(refusal, &flat, env, diags);
                None
            }
        }
    }

    /// The control that a button stands for, fixed as the file loads.
    fn pressed_for(
        &mut self,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Control> {
        let expr = self.one(assign, Type::Text, env, diags)?;
        let named = match self.out.expr(expr) {
            Expr::Const(Const::Text(name)) => Control::named(name),
            _ => None,
        };
        let control = named.filter(|control| !matches!(control, Control::Confirm | Control::Move));
        // Tried by itself, a component has no control yet that its instances give it.
        if control.is_none() && !self.trial {
            let message = "a button's `control` is the one it's pressed for, written out: `back`, \
                           `alt`, `next` or `previous`";
            let source = self.source(env.file);
            diags.add(
                source,
                assign.place(),
                codes::UI_BAD_VALUE,
                message.to_owned(),
            );
        }
        self.out.shortcuts |= control.is_some();
        control
    }

    /// `true` or `false`, for what's fixed as the file loads.
    pub(super) fn literal_flag(
        &mut self,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<bool> {
        self.choice(assign, "`true` or `false`", &FLAGS, env, diags)
    }

    /// A number written out, for what's fixed as the file loads, within `range`.
    pub(super) fn literal_number(
        &mut self,
        assign: &Assign,
        takes: &str,
        (least, most): (f32, f32),
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<f32> {
        let flat = self.flat(&assign.value, env, diags)?;
        let (source, known) = (self.source(env.file), self.known(&flat, true));
        let mut parts = Parts::new(&assign.name.text, takes, source, &known);
        let number = parts.number(least, most);
        match number.and_then(|number| parts.end().map(|_| number)) {
            Ok(number) => Some(number),
            Err(refusal) => {
                self.refuse(refusal, &flat, env, diags);
                None
            }
        }
    }

    /// `focus: group wrap trap first play`.
    pub(super) fn group(
        &mut self,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Option<Group> {
        let flat = self.flat(&assign.value, env, diags)?;
        let source = self.source(env.file);
        let takes = "`group`, then any of `wrap`, `trap` and `first NAME`";
        let mut parts = Parts::new("focus", takes, source, &flat);
        let mut group = Group::default();
        let mut first = None;
        let mut read = || {
            parts.choice(&[("group", ())])?;
            loop {
                if parts.eat("wrap") {
                    group.wrap = true;
                } else if parts.eat("trap") {
                    group.trap = true;
                } else if parts.eat("first") {
                    let part = parts.any()?;
                    first = match &part.lit {
                        Lit::Word(name) => Some((name.clone(), part.span)),
                        _ => return Err(parts.refuse(Some(part))),
                    };
                } else {
                    return Ok(());
                }
            }
        };
        let read: Result<(), Refusal> = read();
        if let Err(refusal) = read.and_then(|()| parts.end().map(|_| ())) {
            self.refuse(refusal, &flat, env, diags);
            return None;
        }
        if let Some((text, span)) = first {
            let name = self.whole_name(&Word { text, span }, env, diags)?;
            self.wanted.push((name.clone(), env.file, span));
            group.first = Some(name);
        }
        self.out.traps |= group.trap;
        Some(group)
    }

    /// `highlight: Name follows selected`: the component's one node, as the container's first.
    pub(super) fn highlight(
        &mut self,
        assign: &'a Assign,
        mark: u64,
        env: &Env<'_, 'a>,
        spot: &Spot,
        diags: &mut Diags,
    ) {
        let Some(flat) = self.flat(&assign.value, env, diags) else {
            return;
        };
        let source = self.source(env.file);
        let takes = "a component's name, maybe with `follows selected`";
        let mut parts = Parts::new("highlight", takes, source, &flat);
        let mut read = || {
            let part = parts.any()?;
            let name = match &part.lit {
                Lit::Word(name) if capital(name) => name.clone(),
                Lit::Word(name) | Lit::Text(name) => {
                    let mut refusal = parts.refuse(Some(part));
                    // `menu.highlight` is a style, and `MenuHighlight` the component that has it.
                    let letters = |name: &str| {
                        let letters = name.chars().filter(char::is_ascii_alphanumeric);
                        letters.collect::<String>().to_ascii_lowercase()
                    };
                    let components = self.linked.scopes[env.file].components.keys();
                    let mut like = components.filter(|known| letters(known) == letters(name));
                    if let Some(like) = like.next() {
                        refusal.message += &format!("; did you mean `{like}`?");
                    }
                    return Err(refusal);
                }
                _ => return Err(parts.refuse(Some(part))),
            };
            let follows = match parts.eat("follows") {
                true => {
                    parts.choice(&[("selected", Follows::Selected), ("focus", Follows::Focus)])?
                }
                false => Follows::Focus,
            };
            let span = part.span;
            Ok((Word { text: name, span }, follows))
        };
        let read: Result<(Word, Follows), Refusal> = read();
        let (name, follows) = match read.and_then(|read| parts.end().map(|_| read)) {
            Ok(read) => read,
            Err(refusal) => return self.refuse(refusal, &flat, env, diags),
        };
        let Some(at) = self.component(&name, env, diags) else {
            return;
        };
        let component = &self.linked.files[at.0].components[at.1];
        if !matches!(component.items.as_slice(), [Item::Node(_)]) {
            let message = format!(
                "`{}` can't be a highlight, which is one node and what's in it",
                component.name.text
            );
            diags.add(source, name.span, codes::UI_BAD_VALUE, message);
            return;
        }
        let Some(args) = self.args(at, &name, None, env, diags) else {
            return;
        };
        if self.trial || self.stack.contains(&at) {
            if self.trial && !self.highlight_single_node(at) {
                let message = format!(
                    "`{}` can't be a highlight, which is one node and what's in it",
                    component.name.text
                );
                diags.add(source, name.span, codes::UI_BAD_VALUE, message);
            }
            return;
        }
        let step = self.out.steps.len();
        self.out.steps.push(Step::Highlight { follows, end: 0 });
        let inner = Env {
            file: at.0,
            component: Some((component, &args)),
            item: None,
            prefix: None,
            slot: None,
            open: self.stack.len() + 1,
            instance: Some((env.file, name.span)),
        };
        let spot = Spot {
            along: Along::Both,
            seed: mix(mark, 5),
            depth: spot.depth + 1,
            top: Top::No,
            highlight: true,
            site: spot.site.or(inner.instance),
            ..spot.clone()
        };
        let before = diags.len();
        self.stack.push(at);
        self.items(&component.items, &inner, &spot, &mut Kin::new(), diags);
        self.stack.pop();
        let past = self.out.steps.len() as u32;
        if let Step::Highlight { end, .. } = &mut self.out.steps[step] {
            *end = past;
        }
        let one_node = matches!(
            self.out.steps.get(step + 1),
            Some(Step::Node(node)) if node.end == past
        );
        if !one_node && !self.full && diags.len() == before {
            let message = format!(
                "`{}` can't be a highlight, which is one node and what's in it",
                component.name.text
            );
            diags.add(source, name.span, codes::UI_BAD_VALUE, message);
        }
    }

    /// Whether `at`, following single-component wrappers, resolves to one root node.
    fn highlight_single_node(&self, mut at: (usize, usize)) -> bool {
        let mut seen = Vec::new();
        for _ in 0..64 {
            if seen.contains(&at) {
                return true;
            }
            seen.push(at);
            let component = &self.linked.files[at.0].components[at.1];
            match component.items.as_slice() {
                [Item::Node(inner)] if !capital(&inner.kind.text) => return true,
                [Item::Node(inner)] => {
                    let components = &self.linked.scopes[at.0].components;
                    let Some(&next) = components.get(&*inner.kind.text) else {
                        return true;
                    };
                    at = next;
                }
                _ => return false,
            }
        }
        true
    }

    /// Reads the properties only `kind` has.
    pub(super) fn does(
        &mut self,
        kind: Kind,
        node: &'a ast::Node,
        draft: &Draft<'_>,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Does {
        let given = |name: &str| node.props.iter().find(|prop| &*prop.name.text == name);
        let missing = |what: &str, diags: &mut Diags| {
            let source = &self.linked.files[env.file].source;
            let a = if kind == Kind::Image { "an" } else { "a" };
            let message = format!("{a} `{}` needs {what}", node.kind.text);
            diags.add(source, node.kind.span, codes::UI_BAD_PROPERTY, message);
        };
        // What can't be read stands in as this, so one fault is told once.
        let none = ExprId(0);
        match kind {
            Kind::Text => {
                if node.text.is_none() {
                    let name = node.name.as_ref().map(|name| &*name.text);
                    match name.filter(|name| self.knows(name, env)) {
                        Some(name) => {
                            let what =
                                format!("its string, which shows data: `text \"{{{name}}}\"`");
                            missing(&what, diags);
                        }
                        None => missing("its string: `text title \"TITLE\"`", diags),
                    }
                }
                let wrap = given("wrap").and_then(|wrap| self.literal_flag(wrap, env, diags));
                let lines = given("lines").and_then(|lines| {
                    let takes = "the most lines it shows, as a whole number";
                    self.literal_number(lines, takes, (1.0, 1000.0), env, diags)
                });
                let reveal = given("reveal");
                Does::Text {
                    wrap: wrap.unwrap_or_default(),
                    lines: lines.unwrap_or_default() as u32,
                    reveal: reveal.and_then(|reveal| self.one(reveal, Type::Number, env, diags)),
                }
            }
            Kind::Image => {
                let source = given("source");
                if source.is_none() {
                    missing("its `source`: `source: \"ui/coin.png\"`", diags);
                }
                let fit = given("fit").and_then(|fit| {
                    let fits = [
                        ("contain", Fit::Contain),
                        ("cover", Fit::Cover),
                        ("stretch", Fit::Stretch),
                    ];
                    let takes = "`contain`, `cover` or `stretch`";
                    self.choice(fit, takes, &fits, env, diags)
                });
                let mask = given("mask").and_then(|mask| self.literal_flag(mask, env, diags));
                let source = source.and_then(|source| self.one(source, Type::Image, env, diags));
                Does::Image {
                    source: source.unwrap_or(none),
                    fit: fit.unwrap_or_default(),
                    mask: mask.unwrap_or_default(),
                }
            }
            Kind::Bar => {
                let value = given("value");
                if value.is_none() {
                    missing("its `value`, from 0 to 1: `value: {health}`", diags);
                }
                let max = given("max");
                let value = value.and_then(|value| match max {
                    Some(_) => self.one(value, Type::Number, env, diags),
                    None => self.share(value, env, diags),
                });
                Does::Bar {
                    value: value.unwrap_or(none),
                    max: max.and_then(|max| self.one(max, Type::Number, env, diags)),
                }
            }
            Kind::Scroll => {
                let fade = given("fade").and_then(|fade| {
                    let takes = "how far in from each edge its children fade, in canvas units";
                    self.literal_number(fade, takes, (0.0, MOST_UNITS), env, diags)
                });
                Does::Scroll {
                    across: draft.axis.unwrap_or_default(),
                    fade: fade.unwrap_or_default(),
                    at: given("at").and_then(|at| self.one(at, Type::Number, env, diags)),
                }
            }
            Kind::Slider => self.slider(node, env, diags),
            Kind::Toggle => Does::Toggle {
                on: given("on").and_then(|on| self.one(on, Type::Flag, env, diags)),
            },
            Kind::Stepper | Kind::Dropdown => {
                let options = given("options");
                if options.is_none() && kind == Kind::Dropdown {
                    missing("its `options`: `options: [\"Low\", \"High\"]`", diags);
                }
                let options = options.map(|options| self.options(options, env, diags));
                let options = options.unwrap_or_default();
                let choice = given("choice");
                let choice = choice.and_then(|given| {
                    let choice = self.one(given, Type::Number, env, diags)?;
                    if let (Expr::Const(Const::Number(at)), Options::Texts(texts)) =
                        (self.out.expr(choice), &options)
                        && (at.fract() != 0.0 || !(0.0..texts.len() as f64).contains(at))
                    {
                        let message = format!(
                            "`choice` is an option's place, from 0 to {}",
                            texts.len().saturating_sub(1)
                        );
                        let source = self.source(env.file);
                        diags.add(source, given.place(), codes::UI_BAD_VALUE, message);
                    }
                    Some(choice)
                });
                let text = given("text");
                let text = text.and_then(|text| self.one(text, Type::Text, env, diags));
                Does::Choice {
                    options,
                    choice,
                    text,
                }
            }
            Kind::Field => {
                let most = given("most").and_then(|most| {
                    let takes = "the most characters it holds, as a whole number";
                    self.literal_number(most, takes, (1.0, MOST_TYPED), env, diags)
                });
                Does::Field {
                    hint: given("hint").and_then(|hint| self.one(hint, Type::Text, env, diags)),
                    most: most.unwrap_or(64.0) as u32,
                }
            }
            Kind::Prompt => match (given("control"), given("action")) {
                (Some(control), None) => {
                    let expr = self.one(control, Type::Text, env, diags);
                    if let Some(expr) = expr
                        && let Expr::Const(Const::Text(name)) = self.out.expr(expr)
                        && Control::named(name).is_none()
                        && !self.trial
                    {
                        let names = Control::NAMED.map(|(name, _)| name);
                        let message = format!(
                            "`{}` is no control: they are {}{}. A game's own is an `action`",
                            brief(name),
                            names.join(", "),
                            suggest(name, names).trim_end_matches('?')
                        );
                        let source = self.source(env.file);
                        diags.add(source, control.place(), codes::UI_BAD_VALUE, message);
                    }
                    Does::Control(expr.unwrap_or(none))
                }
                (None, Some(action)) => {
                    let action = self.one(action, Type::Text, env, diags);
                    Does::Action(action.unwrap_or(none))
                }
                _ => {
                    missing(
                        "one of `control`, such as `control: confirm`, and `action`, a game's own",
                        diags,
                    );
                    Does::Nothing
                }
            },
            Kind::Row | Kind::Column | Kind::Stack | Kind::Spacer | Kind::Area | Kind::Button => {
                Does::Nothing
            }
        }
    }

    pub(super) fn slider(
        &mut self,
        node: &'a ast::Node,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Does {
        let given = |name: &str| node.props.iter().find(|prop| &*prop.name.text == name);
        let [value, min, max, step] = ["value", "min", "max", "step"]
            .map(|name| given(name).and_then(|given| self.one(given, Type::Number, env, diags)));
        // `None` for one that data gives.
        let number = |expr: Option<ExprId>, default: f64| match expr {
            None => Some(default),
            Some(expr) => match self.out.expr(expr) {
                Expr::Const(Const::Number(number)) => Some(*number),
                _ => None,
            },
        };
        if let (Some(least), Some(most)) = (number(min, 0.0), number(max, 1.0)) {
            let wrong = if most <= least {
                given("max").or(given("min")).map(|at| {
                    let left_out = |name| match given(name) {
                        Some(_) => "",
                        None => " where it's left out",
                    };
                    let message = format!(
                        "`max` is {most}{}, and it must be above `min`, which is {least}{}",
                        left_out("max"),
                        left_out("min")
                    );
                    (at, message)
                })
            } else if let Some(value) = number(value, least)
                && !(least..=most).contains(&value)
            {
                given("value").map(|at| {
                    let message = format!(
                        "`value` is from `min` to `max`, and {value} isn't from {least} to {most}"
                    );
                    (at, message)
                })
            } else if number(step, 0.0).is_some_and(|step| step < 0.0) {
                given("step").map(|at| (at, "`step` is 0, for none, or above it".to_owned()))
            } else {
                None
            };
            let read = |given: Option<&Assign>| given.is_none_or(|given| !given.value.is_empty());
            let read = ["value", "min", "max", "step"]
                .iter()
                .all(|name| read(given(name)));
            if let Some((at, message)) = wrong.filter(|_| read && !self.trial) {
                let source = self.source(env.file);
                diags.add(source, at.place(), codes::UI_BAD_VALUE, message);
            }
        }
        let adjust = given("adjust").and_then(|adjust| {
            let takes = "`code`, so left and right give `Stepped` and code sets the value";
            self.choice(adjust, takes, &[("code", true)], env, diags)
        });
        Does::Slider {
            value,
            min,
            max,
            step,
            by_code: adjust.unwrap_or_default(),
        }
    }

    /// Refuses a `fill` of a bar's own without a `padding`: its track covers it, and its part
    /// `fill` is what was meant.
    pub(super) fn bar_fill(
        &mut self,
        node: &ast::Node,
        base: StyleId,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) {
        let given = |name: &str| node.props.iter().find(|prop| &*prop.name.text == name);
        let pads = given("padding").is_some() || self.styles.gives(base, Prop::Padding);
        let place = match (given("fill"), given("style")) {
            (Some(fill), _) => fill.name.span,
            (None, Some(style)) if self.styles.gives(base, Prop::Fill) => style.place(),
            (None, None) if self.styles.gives(base, Prop::Fill) => node.kind.span,
            _ => return,
        };
        if !pads {
            let message = "a bar's own `fill` is behind its track, which covers it. Color its \
                           parts in its style: `style health: bar { part fill { fill: #ff0000 } \
                           }`. With a `padding`, its own `fill` frames it";
            diags.add(
                self.source(env.file),
                place,
                codes::UI_BAD_PROPERTY,
                message,
            );
        }
    }

    /// The `value` of a bar without a `max`: a number from 0 to 1, as each default that the data
    /// has for it must be.
    fn share(&mut self, assign: &Assign, env: &Env<'_, 'a>, diags: &mut Diags) -> Option<ExprId> {
        let share = self.one(assign, Type::Number, env, diags)?;
        let past = |value: &Const| match value {
            Const::Number(number) if !(0.0..=1.0).contains(number) => Some(*number),
            _ => None,
        };
        let holds = |slot: u16| self.out.slots.get(slot as usize);
        let found = match self.out.expr(share) {
            Expr::Const(value) => past(value).map(|past| (past, None)),
            Expr::Slot(slot) => holds(*slot).and_then(|slot| match &slot.holds {
                Holds::One(value) => past(value).map(|past| (past, Some(slot.name.clone()))),
                Holds::List(_) => None,
            }),
            Expr::Field { list, field } => holds(*list).and_then(|slot| match &slot.holds {
                Holds::List(list) => {
                    let name = list.fields.get(*field as usize)?.0.clone();
                    let mut values = list
                        .items
                        .iter()
                        .filter_map(|(_, values)| values.get(*field as usize).and_then(past));
                    values.next().map(|past| (past, Some(name)))
                }
                Holds::One(_) => None,
            }),
            _ => None,
        };
        if let Some((past, name)) = found.filter(|_| !self.trial) {
            let message = match name {
                Some(name) => format!(
                    "a bar is full at its `max`, which is 1 where it's left out, and `{name}` is \
                     {past} in `data`: write the most it can be, such as `max: 100`, or data that \
                     is, `max: {{most}}`"
                ),
                None => format!(
                    "a bar is full at its `max`, which is 1 where it's left out, and this is \
                     {past}: write the most it can be, such as `max: 100`"
                ),
            };
            let span = assign.place();
            let code = codes::UI_BAD_VALUE;
            let flat = self.flat(&assign.value, env, &mut Diags::default());
            let flat = flat.unwrap_or_default();
            self.refuse(
                Refusal {
                    span,
                    code,
                    message,
                },
                &flat,
                env,
                diags,
            );
        }
        Some(share)
    }

    /// `options: ["Low", "High"]`, or a list whose items' `label` fields they are.
    pub(super) fn options(
        &mut self,
        assign: &Assign,
        env: &Env<'_, 'a>,
        diags: &mut Diags,
    ) -> Options {
        let source = self.source(env.file);
        let refuse = |span, code, message: &str, diags: &mut Diags| {
            diags.add(source, span, code, message);
            Options::None
        };
        let takes = "`options` takes strings, such as `[\"Low\", \"High\"]`, or a list of `data` \
                     whose items have a `label`";
        let [part] = assign.value.as_slice() else {
            if assign.value.is_empty() {
                return Options::None;
            }
            return refuse(assign.place(), codes::UI_BAD_VALUE, takes, diags);
        };
        match &part.what {
            What::List(texts) if (1..=MOST_OPTIONS).contains(&texts.len()) => {
                let mut options = Vec::new();
                for text in texts {
                    let What::Said(said) = &text.what else {
                        continue;
                    };
                    options.extend(match said.as_slice() {
                        [Said::Text(text)] => Some(self.constant(Const::Text(text.clone()))),
                        _ => match self.reading(text, env, diags) {
                            Some(Lit::Read { expr, .. }) => Some(expr),
                            _ => None,
                        },
                    });
                }
                let start = self.out.options.len() as u32;
                self.out.options.extend(options);
                Options::Texts(start..self.out.options.len() as u32)
            }
            What::List(_) => {
                let message = format!("`options` has from 1 to {MOST_OPTIONS} strings");
                refuse(part.span, codes::UI_BAD_VALUE, &message, diags)
            }
            What::Bound(bound, _) => {
                let Some(given) = self.bound(bound, env, diags) else {
                    return Options::None;
                };
                let Type::List(list) = given.ty else {
                    if given.ty == Type::Any {
                        return Options::None;
                    }
                    return refuse(part.span, codes::UI_WRONG_TYPE, takes, diags);
                };
                let Holds::List(shape) = &self.out.slots[list as usize].holds else {
                    return Options::None;
                };
                let label = shape
                    .fields
                    .iter()
                    .position(|(name, value)| &**name == "label" && value.ty() == Type::Text);
                match label {
                    Some(field) => Options::List {
                        list,
                        field: field as u16,
                    },
                    None => {
                        let message = "`options` shows each item's `label`, and this list's items \
                                       have no text of that name";
                        refuse(part.span, codes::UI_NO_DATA, message, diags)
                    }
                }
            }
            _ => refuse(part.span, codes::UI_BAD_VALUE, takes, diags),
        }
    }
}

/// What a node's braces say, as it's read.
pub(super) struct Draft<'a> {
    pub(super) style: Option<StyleId>,
    pub(super) text: Option<ExprId>,
    pub(super) sets: Vec<Set>,
    pub(super) bound: Vec<(Set, Vec<Hole>)>,
    pub(super) show: Option<ExprId>,
    pub(super) keeps_room: bool,
    pub(super) disabled: Option<ExprId>,
    pub(super) selected: Option<ExprId>,
    pub(super) watch: Option<ExprId>,
    pub(super) shortcut: Option<Control>,
    pub(super) stands: bool,
    pub(super) parts_first: bool,
    /// Whether a scroll goes across.
    pub(super) axis: Option<bool>,
    pub(super) stagger: f32,
    pub(super) group: Option<Group>,
    pub(super) highlight: Option<&'a Assign>,
}

impl Draft<'_> {
    pub(super) fn new(node: &ast::Node) -> Self {
        Self {
            style: None,
            text: None,
            sets: Vec::with_capacity(node.props.len()),
            bound: Vec::new(),
            show: None,
            keeps_room: false,
            disabled: None,
            selected: None,
            watch: None,
            shortcut: None,
            stands: false,
            parts_first: false,
            axis: None,
            stagger: 0.0,
            group: None,
            highlight: None,
        }
    }
}

/// Why a node of `kind` doesn't take `prop`, or `None` if it does.
fn refuses(kind: Kind, prop: Prop) -> Option<String> {
    let (word, name) = (kind.name(), prop.name());
    let says = kind == Kind::Text || kind == Kind::Prompt || kind.is_control();
    match prop {
        _ if kind == Kind::Spacer => {
            Some("a spacer is only room, sized after its kind: `spacer 24`".to_owned())
        }
        Prop::Gap if kind == Kind::Stack => {
            Some("a stack's children are over one another, so it has no `gap`".to_owned())
        }
        Prop::Gap | Prop::Align | Prop::Clip if !kind.holds_nodes() => Some(format!(
            "a `{word}` holds no nodes, so it has no `{name}`{}",
            match prop {
                Prop::Align => ". `anchor` places it, and `text.align` a text's lines",
                _ => "",
            }
        )),
        _ if prop.is_text() && !says => Some(format!(
            "a `{word}` has no text of its own, and texts in it don't take its `{name}`: set it on \
             them, or in their style"
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::codes;
    use crate::library::Library;
    use crate::testing::NoFiles;

    /// A highlight rejects components that expand via indirection to zero or multiple root nodes,
    /// while still accepting a single-node wrapper component.
    #[test]
    fn highlight_rejects_component_indirection_with_zero_or_multiple_nodes() {
        let two = "
            component Two() { stack; stack }
            component WrapTwo() { Two }
            column { highlight: WrapTwo; button a }
        ";
        let empty = "
            component Empty() { }
            component WrapEmpty() { Empty }
            column { highlight: WrapEmpty; button a }
        ";
        let branch = "
            component Cond(on = true) { if on { stack } }
            component WrapCond() { Cond }
            column { highlight: WrapCond; button a }
        ";
        let unused_two = "
            component Two() { stack; stack }
            component WrapTwo() { Two }
            component Unused() { column { highlight: WrapTwo; button a } }
            button ok
        ";
        for (label, src) in [
            ("two", two),
            ("empty", empty),
            ("branch", branch),
            ("unused_two", unused_two),
        ] {
            let mut lib = Library::new();
            let diags = lib
                .load("test.ui", src, &mut NoFiles)
                .expect_err("must reject invalid highlight");
            let bad = diags.iter().any(|d| d.code == codes::UI_BAD_VALUE);
            assert!(bad, "{label}: {diags:?}");
        }

        let one = "
            component Inner() { stack { stack } }
            component WrapOne() { Inner }
            column { highlight: WrapOne; button a }
        ";
        let mut lib = Library::new();
        let loaded = lib.load("test.ui", one, &mut NoFiles);
        loaded.expect("single-node wrapper highlight is valid");
    }
}
