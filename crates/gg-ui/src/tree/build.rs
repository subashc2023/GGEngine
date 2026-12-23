//! Makes a tree's nodes from a template, each with what the one of its identity had.

use std::ops::Range;
use std::sync::Arc;

use gg_core::math::Vec2;

use super::edit::{changes, fits, next};
use super::{Branch, MOST_NODES, OptionFrom, Read, Reader, Touched, Was, What, clear, dragged};
use super::{now, shows_value, tells};
use crate::codes;
use crate::data::reserve;
use crate::diag::{Warnings, brief};
use crate::host::{Assets, Device, Frame, Rect};
use crate::node::{
    Box_, Dirty, Follows, Highlight, Kind, Life, Look, Measured, Node, Part, Role, States, Tree,
    Widget, hash, mix, write_key,
};
use crate::style::{Event, Sheet, StyleId};
use crate::template::{
    Compiled, Does, ExprId, Options, Step, TemplateId, TemplateNode, Values, cased,
};
use crate::ui::{Open, UiState};
use crate::widgets::{self, OPTIONS, PartNode};

/// A control's own text, which comes before what's in its braces.
const LABEL: PartNode = PartNode {
    part: Part::Label,
    nth: 0,
    kind: Kind::Text,
    says: "",
    inside: &[],
};

/// What nodes are made under.
#[derive(Clone, Copy)]
struct Above {
    parent: Option<u32>,
    ident: u64,
    shows: bool,
    control: Option<u32>,
    /// The list and the item that the `for` around is at.
    item: Option<(u16, u32)>,
    /// Whether the nodes are right in the `for`, so their identities take the item's key.
    keyed: bool,
    /// Set for the top node of a highlight.
    highlight: Option<Follows>,
}

struct Builder<'a> {
    reader: Reader<'a>,
    sheet: &'a Sheet,
    assets: &'a mut dyn Assets,
    device: Device,
    old: &'a Tree,
    tree: &'a mut Tree,
    came: &'a mut Vec<Option<u32>>,
    texts: &'a mut u32,
    pulses: &'a mut Vec<(u32, Event)>,
    warnings: &'a mut Warnings,
    /// The widget of the old tree that the pointer holds.
    dragged: Option<u32>,
    /// Whether the file was read again, so a text that differs isn't the data's doing.
    reloaded: bool,
    /// The most nodes there may be once an item is made, so what comes after has room.
    most: usize,
    /// The text being worked out.
    raw: String,
}

/// Builds `ui`'s next tree in its spare one, from its template and data as they are, and puts
/// what's open and the pulses in the new tree's terms.
///
/// `reloaded` says that the template isn't the one the old tree was built from.
pub(super) fn build(ui: &mut UiState, frame: &mut Frame<'_>, reloaded: bool) {
    let dragged = dragged(ui);
    let compiled: &Compiled = &ui.compiled;
    let template = &compiled.template;
    let steps = 0..template.steps.len() as u32;
    clear(&mut ui.spare);
    ui.came.clear();
    let mut waiting = std::mem::take(&mut ui.pulses);
    let raw = std::mem::take(&mut ui.spare.binds.raw);
    let mut builder = Builder {
        reader: Reader {
            template,
            model: &ui.model,
        },
        sheet: &compiled.sheet,
        assets: &mut *frame.assets,
        device: frame.ambient.device,
        old: &ui.tree,
        tree: &mut ui.spare,
        came: &mut ui.came,
        texts: &mut ui.texts,
        pulses: &mut ui.pulses,
        warnings: &mut ui.warnings,
        dragged,
        reloaded,
        most: 0,
        raw,
    };
    builder.most = MOST_NODES.saturating_sub(builder.cost(steps.clone()));
    builder.steps(
        steps,
        &Above {
            parent: None,
            ident: 0,
            shows: ui.shown,
            control: None,
            item: None,
            keyed: false,
            highlight: None,
        },
    );
    ui.open = ui.open.and_then(|open| builder.open(open));
    builder.place_highlights();
    let raw = builder.raw;
    let (old, new) = (&ui.tree, &mut ui.spare);
    waiting.retain_mut(|(node, _)| {
        let found = now(old, new, *node);
        *node = found.unwrap_or_default();
        found.is_some()
    });
    ui.pulses.extend(waiting);
    let binds = &mut new.binds;
    binds.raw = raw;
    binds.sort(template.slots.len());
    binds.seen = ui.model.clock();
    binds.shown = ui.shown;
    let live = new.text.len();
    reserve(&mut new.text, live);
    binds.spare.clear();
    reserve(&mut binds.spare, live);
}

impl Builder<'_> {
    /// How many nodes `steps` make at most, with one item of each list.
    fn cost(&self, steps: Range<u32>) -> usize {
        fn count(parts: &[PartNode]) -> usize {
            parts.iter().map(|part| 1 + count(part.inside)).sum()
        }
        let steps = &self.reader.template.steps[steps.start as usize..steps.end as usize];
        let cost = |step: &Step| match step {
            Step::Node(node) => 1 + count(widgets::parts(node.kind)) + usize::from(labeled(node)),
            Step::For { .. } | Step::If { .. } | Step::Highlight { .. } => 0,
        };
        steps.iter().map(cost).sum()
    }

    fn steps(&mut self, range: Range<u32>, above: &Above) {
        let template = self.reader.template;
        let mut at = range.start;
        while at < range.end {
            let step = &template.steps[at as usize];
            match *step {
                Step::Node(ref node) => self.node(TemplateId(at), node, above),
                Step::For { list, end } => self.items(list, at + 1..end, above),
                Step::If { test, other, end } => {
                    let item = above.item.map(|(_, item)| item);
                    let held = template.flag(test, self.reader.model, item);
                    let branches = &mut self.tree.binds.branches;
                    let branch = branches.len() as u32;
                    branches.push(Branch { test, item, held });
                    self.reads(test, item, What::Branch, branch);
                    let taken = if held { at + 1..other } else { other..end };
                    self.steps(taken, above);
                }
                Step::Highlight { follows, end } => {
                    let above = Above {
                        highlight: Some(follows),
                        control: None,
                        ..*above
                    };
                    self.steps(at + 1..end, &above);
                }
            }
            at = step.end();
        }
    }

    /// Makes `body` for each item of `list`, as many as there's room for.
    fn items(&mut self, list: u16, body: Range<u32>, above: &Above) {
        let cost = self.cost(body.clone());
        for item in 0..self.reader.model.len(list) {
            if self.tree.nodes.len() + cost > self.most {
                let name = &self.reader.template.slots[list as usize].name;
                let count = self.reader.model.len(list);
                self.warnings.once(codes::UI_TOO_MANY_NODES, name, |ui| {
                    format!(
                        "UI `{ui}` has room for {item} of the {count} items of `{name}`: it holds \
                         at most {MOST_NODES} nodes"
                    )
                });
                return;
            }
            let above = Above {
                item: Some((list, item)),
                keyed: true,
                ..*above
            };
            self.steps(body.clone(), &above);
        }
    }

    /// Notes that `what` of `at` reads `expr` for item `item`.
    fn reads(&mut self, expr: ExprId, item: Option<u32>, what: What, at: u32) {
        let found = &mut self.tree.binds.found;
        self.reader.each(expr, item, &mut |slot, of| {
            found.push(Read { slot, of, what, at });
        });
    }

    fn reads_some(&mut self, expr: Option<ExprId>, item: Option<u32>, what: What, at: u32) {
        if let Some(expr) = expr {
            self.reads(expr, item, what, at);
        }
    }

    /// Notes what the properties of `from` that read data read, which node `at` has.
    fn reads_style(&mut self, from: &TemplateNode, item: Option<u32>, at: u32) {
        for expr in self.reader.template.own_reads(from) {
            self.reads(expr, item, What::Style, at);
        }
    }

    /// The whole name of `from` for the item it's made for. A kept node's own, if it's the same.
    fn name(&mut self, from: &TemplateNode, above: &Above, kept: Option<u32>) -> Option<Arc<str>> {
        let name = from.name.as_ref()?;
        let Some((list, item)) = above.item else {
            return Some(name.clone());
        };
        self.raw.clear();
        self.raw.push_str(name);
        self.raw.push(':');
        write_key(self.reader.model.key(list, item), &mut self.raw);
        let known = kept.and_then(|at| self.old.nodes[at as usize].name.as_ref());
        let known = known.filter(|known| ***known == *self.raw);
        Some(known.cloned().unwrap_or_else(|| self.raw.as_str().into()))
    }

    /// Whether the tree has a node of `ident`, or one of `name`.
    fn taken(&self, ident: u64, name: Option<&Arc<str>>) -> bool {
        let named = name.and_then(|name| {
            let at = *self.tree.by_name.get(&hash(name))?;
            self.tree.nodes[at as usize].name.as_ref()
        });
        self.tree.by_ident.contains_key(&ident) || named.is_some_and(|named| Some(named) == name)
    }

    fn node(&mut self, id: TemplateId, from: &TemplateNode, above: &Above) {
        let item = above.item.map(|(_, item)| item);
        let mut ident = mix(above.ident, from.mark);
        if let Some((list, item)) = above.item.filter(|_| above.keyed) {
            ident = mix(ident, self.reader.model.key_hash(list, item));
        }
        let kept = self.old.by_ident.get(&ident).copied();
        let name = self.name(from, above, kept);
        if self.taken(ident, name.as_ref()) {
            let about = from.name.as_deref().unwrap_or(from.kind.name());
            self.warnings.once(codes::UI_DUPLICATE_NAME, about, |ui| {
                let name = brief(name.as_deref().unwrap_or(about));
                format!(
                    "UI `{ui}` makes two nodes named `{name}` at once, in two `if`s that both hold \
                     or for two lists, so it leaves out the second: name one otherwise"
                )
            });
            return;
        }
        let at = self.tree.nodes.len() as u32;
        let control = match from.kind.is_control() {
            true => Some(at),
            false => above.control,
        };
        let widget = self.widget(from, item, at, kept);
        let states = self.states(from, item, &widget, control, kept);
        let visible = self.reader.flag(from.show, item).unwrap_or(true);
        let shows = above.shows && visible;
        let role = match above.highlight {
            None => Role::Written,
            Some(follows) => {
                let highlights = &mut self.tree.highlights;
                highlights.push(Highlight {
                    node: at,
                    of: above.parent.unwrap_or_default(),
                    follows,
                    child: None,
                    rect: Rect::default(),
                });
                Role::Highlight(highlights.len() as u16 - 1)
            }
        };
        let changed = kept.is_some_and(|kept| {
            let was = &self.old.nodes[kept as usize].widget;
            !self.reloaded && shows && changes(was, &widget)
        });
        if changed && (from.kind.is_control() || control.is_none() && from.watch.is_none()) {
            self.pulses.push((at, Event::Change));
        }
        if let Some(watch) = from.watch {
            let mark = self.reader.mark(watch, item, &mut self.raw);
            let was = kept.and_then(|kept| self.old.binds.watched(kept));
            self.tree.binds.watched.push((at, mark));
            if shows && !self.reloaded && was.is_some_and(|was| was != mark) {
                self.pulses.push((at, Event::Change));
            }
        }
        self.push(
            Node {
                ident,
                kind: from.kind,
                role,
                name,
                parent: above.parent,
                end: at + 1,
                control,
                from: id,
                item,
                style: from.style,
                states,
                visible,
                keeps_room: from.keeps_room,
                shows,
                disabled: states.has(States::DISABLED) && from.kind.is_control(),
                aside: from.stands,
                text: 0..0,
                text_version: 0,
                dirty: Dirty::STYLE,
                life: Life::Gone,
                widget,
            },
            kept,
        );
        self.bind(from, item, at);
        if from.kind == Kind::Text {
            self.says(at);
        }
        let inside = Above {
            parent: Some(at),
            ident,
            shows,
            control,
            keyed: false,
            highlight: None,
            ..*above
        };
        if labeled(from) {
            self.part(&LABEL, id, from, at, &inside);
        }
        let parts = widgets::parts(from.kind);
        let (first, last) = match from.parts_first {
            true => (parts, &[][..]),
            false => (&[][..], parts),
        };
        for part in first {
            self.part(part, id, from, at, &inside);
        }
        self.steps(id.0 + 1..from.end, &inside);
        for part in last {
            self.part(part, id, from, at, &inside);
        }
        self.tree.nodes[at as usize].end = self.tree.nodes.len() as u32;
    }

    /// What node `at` holds: what the data gives it, and its own of what it held.
    fn widget(
        &mut self,
        from: &TemplateNode,
        item: Option<u32>,
        at: u32,
        kept: Option<u32>,
    ) -> Widget {
        let options = self.options(from, item);
        let touched = kept.and_then(|kept| self.old.binds.touched(kept));
        let players = touched.filter(|touched| {
            let bound = self.reader.template.bound_value(from).is_some();
            bound && (self.dragged == kept || !self.reader.answered(from, touched.since))
        });
        if let Some(Touched { since, .. }) = players {
            self.tree.binds.touched.push(Touched { node: at, since });
        }
        let was = kept.map(|kept| Was {
            widget: &self.old.nodes[kept as usize].widget,
            players: players.is_some(),
            // A file read again doesn't scroll anything.
            since: match self.reloaded {
                true => u64::MAX,
                false => self.old.binds.seen,
            },
        });
        let (assets, name) = (&mut *self.assets, &mut self.raw);
        (self.reader).widget(from, item, options, was.as_ref(), assets, name)
    }

    /// The options of `from`, a range of the tree's. Widgets that say the same share theirs.
    fn options(&mut self, from: &TemplateNode, item: Option<u32>) -> Range<u32> {
        let Does::Choice { options, .. } = &from.does else {
            return 0..0;
        };
        let reader = self.reader;
        let start = self.tree.options.len() as u32;
        let (like, count) = match options {
            Options::None => return 0..0,
            Options::Texts(texts) => {
                let texts = texts.start as usize..texts.end as usize;
                let exprs = &reader.template.options[texts.clone()];
                let alike = !exprs.iter().any(|expr| reader.reads_item(*expr));
                (
                    alike.then(|| mix(1, texts.start as u64)),
                    texts.len() as u32,
                )
            }
            Options::List { list, .. } => (Some(mix(2, u64::from(*list))), reader.model.len(*list)),
        };
        if let Some(&shared) = like.and_then(|like| self.tree.binds.shared.get(&like)) {
            return shared..shared + count;
        }
        for nth in 0..count {
            let at = start + nth;
            let from = match options {
                Options::List { list, field } => {
                    let (slot, of) = (*list, Some((*field, nth)));
                    let what = What::Option;
                    self.tree.binds.found.push(Read { slot, of, what, at });
                    OptionFrom::Field {
                        list: *list,
                        item: nth,
                        field: *field,
                    }
                }
                Options::Texts(texts) => {
                    let expr = reader.template.options[(texts.start + nth) as usize];
                    self.reads(expr, item, What::Option, at);
                    OptionFrom::Text(expr, item)
                }
                Options::None => break,
            };
            let text = self.tree.text.len();
            reader.option(from, &mut self.tree.text);
            let text = self.cut(text);
            self.tree.options.push(text);
            self.tree.binds.options.push(from);
        }
        if let Some(like) = like {
            self.tree.binds.shared.insert(like, start);
        }
        start..start + count
    }

    /// The states of a node of `from` as it's made: what the data and its value give it, and what
    /// input gave the one it was. Input works them all out again before anything is styled.
    fn states(
        &self,
        from: &TemplateNode,
        item: Option<u32>,
        widget: &Widget,
        control: Option<u32>,
        kept: Option<u32>,
    ) -> States {
        let device = match self.device {
            Device::Keys => States::KEYS,
            Device::Pad(_) => States::PAD,
        };
        let own = self.reader.states(from, item) | device;
        let given = States::PRESS | States::FOCUS | States::HOVER;
        match control {
            Some(_) if from.kind.is_control() => {
                let was = kept.map_or(States::NONE, |kept| self.old.nodes[kept as usize].states);
                own.with(States::ON, *widget == Widget::Toggle { on: true }) | was & given
            }
            Some(control) => {
                let shared = given | States::DISABLED | States::SELECTED | States::ON;
                own | self.tree.nodes[control as usize].states & shared
            }
            None => own,
        }
    }

    /// Adds `node`, with what the node it was had.
    fn push(&mut self, node: Node, kept: Option<u32>) {
        let (tree, old) = (&mut *self.tree, self.old);
        let at = tree.nodes.len() as u32;
        tree.by_ident.insert(node.ident, at);
        if let Some(name) = &node.name {
            tree.by_name.entry(hash(name)).or_insert(at);
        }
        self.came.push(kept);
        tree.lines.push(None);
        tree.line_soft.push(0..0);
        let Some(was) = kept.map(|kept| kept as usize) else {
            tree.boxes.push(Box_::of(node.kind));
            tree.nodes.push(node);
            tree.target.push(Look::default());
            tree.shown.push(Look::default());
            tree.base.push(Rect::default());
            tree.was.push(None);
            tree.glide.push(Vec2::ZERO);
            tree.rects.push(Rect::default());
            tree.clips.push(None);
            tree.scales.push(1.0);
            tree.opacities.push(1.0);
            tree.measured.push(Measured::default());
            return;
        };
        let life = old.nodes[was].life;
        tree.nodes.push(Node { life, ..node });
        tree.boxes.push(old.boxes[was]);
        tree.target.push(old.target[was]);
        tree.shown.push(old.shown[was]);
        tree.base.push(old.base[was]);
        // One made by a rebuild that no layout followed hasn't been anywhere.
        let laid = old.was[was].is_some() || old.base[was] != Rect::default();
        tree.was.push(laid.then_some(old.base[was]));
        tree.glide.push(old.glide[was]);
        tree.rects.push(old.rects[was]);
        tree.clips.push(old.clips[was]);
        tree.scales.push(old.scales[was]);
        tree.opacities.push(old.opacities[was]);
        tree.measured.push(old.measured[was]);
    }

    /// Notes what node `at`, made from `from`, reads. Its parts' texts are noted with them.
    fn bind(&mut self, from: &TemplateNode, item: Option<u32>, at: u32) {
        let template = self.reader.template;
        self.reads_style(from, item, at);
        for (_, expr) in &template.flags[from.flags.start as usize..from.flags.end as usize] {
            self.reads(*expr, item, What::States, at);
        }
        self.reads_some(from.disabled, item, What::States, at);
        self.reads_some(from.selected, item, What::States, at);
        self.reads_some(from.show, item, What::Show, at);
        self.reads_some(from.watch, item, What::Watch, at);
        if from.kind == Kind::Text {
            self.reads_some(from.text, item, What::Text, at);
        }
        let held = match &from.does {
            Does::Text { reveal, .. } => [*reveal, None, None, None],
            Does::Image { source, .. } => [Some(*source), None, None, None],
            Does::Bar { value, max } => [Some(*value), *max, None, None],
            Does::Scroll { at, .. } => [*at, None, None, None],
            Does::Slider {
                value,
                min,
                max,
                step,
                ..
            } => [*value, *min, *max, *step],
            Does::Toggle { on } => [*on, None, None, None],
            Does::Choice { choice, .. } => [*choice, None, None, None],
            Does::Nothing | Does::Field { .. } | Does::Control(_) | Does::Action(_) => [None; 4],
        };
        for expr in held.into_iter().flatten() {
            self.reads(expr, item, What::Widget, at);
        }
    }

    /// Makes `part` of the widget `owner`, and those in it.
    fn part(
        &mut self,
        part: &PartNode,
        id: TemplateId,
        from: &TemplateNode,
        owner: u32,
        above: &Above,
    ) {
        let mark = mix(part.part as u64 + 1, u64::from(part.nth));
        let ident = mix(above.ident, mark);
        let kept = self.old.by_ident.get(&ident).copied();
        let owns = &self.tree.nodes[owner as usize];
        let widget = match part.kind {
            _ if widgets::shares(from.kind, part.part) => {
                let was = kept.map(|kept| &self.old.nodes[kept as usize].widget);
                match was {
                    // On its way to the value, which motion moves.
                    Some(Widget::Share(share)) => Widget::Share(*share),
                    _ => Widget::Share(widgets::share(&owns.widget).unwrap_or_default()),
                }
            }
            Kind::Text => Widget::Text {
                wrap: false,
                most: 0,
                reveal: None,
            },
            _ => Widget::None,
        };
        let at = self.tree.nodes.len() as u32;
        let item = above.item.map(|(_, item)| item);
        let style = match part.part {
            Part::Own => StyleId::PLAIN,
            part => self.sheet.part(from.style, part),
        };
        let node = Node {
            ident,
            kind: part.kind,
            role: Role::Part(part.part, part.nth),
            name: None,
            parent: above.parent,
            end: at + 1,
            control: above.control,
            from: id,
            item,
            style,
            states: owns.states,
            visible: true,
            keeps_room: false,
            shows: above.shows,
            disabled: false,
            aside: false,
            text: 0..0,
            text_version: 0,
            dirty: Dirty::STYLE,
            life: Life::Gone,
            widget,
        };
        self.push(node, kept);
        self.part_text(part, from, item, at);
        let inside = Above {
            parent: Some(at),
            ident,
            ..*above
        };
        for part in part.inside {
            self.part(part, id, from, owner, &inside);
        }
        self.tree.nodes[at as usize].end = self.tree.nodes.len() as u32;
    }

    /// Gives part `at` its text, and notes what that reads.
    fn part_text(&mut self, part: &PartNode, from: &TemplateNode, item: Option<u32>, at: u32) {
        // They're written as their control's, or their prompt's, own `text` properties say.
        if let Part::Label | Part::Cap | Part::Icon | Part::Key = part.part {
            self.reads_style(from, item, at);
        }
        // The row that a prompt's keys are in has what's on all of them.
        let row = (part.part, part.kind) == (Part::Keys, Kind::Row);
        if part.kind != Kind::Text && !row {
            return;
        }
        match (part.part, &from.does) {
            (Part::Label, Does::Field { .. })
                if self.reader.template.bound_value(from).is_none() =>
            {
                return self.typed(from, item, at);
            }
            (Part::Label, _) => self.reads_some(from.text, item, What::Text, at),
            (Part::Hint, Does::Field { hint, .. }) => {
                self.reads_some(*hint, item, What::Text, at);
            }
            (Part::Value, Does::Choice { text, .. }) => {
                self.reads_some(*text, item, What::Text, at);
            }
            (
                Part::Cap | Part::Icon | Part::Keys | Part::Key,
                Does::Control(expr) | Does::Action(expr),
            ) => {
                self.reads(*expr, item, What::Prompt, at);
                let binds = &mut self.tree.binds;
                let start = binds.prompted.len() as u32;
                let (name, into) = (&mut self.raw, &mut binds.prompted);
                let of = (part.part, part.nth, from);
                (self.reader).prompt(of, item, self.device, self.assets, name, into);
                binds.prompts.push((at, start..binds.prompted.len() as u32));
            }
            _ => {}
        }
        self.says(at);
    }

    /// Gives a field's text `at` what's typed in it, or at first what its file writes.
    fn typed(&mut self, from: &TemplateNode, item: Option<u32>, at: u32) {
        self.raw.clear();
        match self.came[at as usize] {
            Some(was) => {
                let text = &self.old.nodes[was as usize].text;
                let typed = &self.old.text[text.start as usize..text.end as usize];
                self.raw.push_str(typed);
            }
            None => {
                if let Some(text) = from.text {
                    let model = self.reader.model;
                    (self.reader.template).write(text, model, item, &mut self.raw);
                }
            }
        }
        let start = self.tree.text.len();
        self.tree.text.push_str(&self.raw);
        self.put(at, start);
    }

    /// Gives node `at` what it says, in the case it had: a new one's is put on once it's styled.
    fn says(&mut self, at: u32) {
        self.raw.clear();
        if !self.reader.says(self.tree, at, &mut self.raw) {
            return;
        }
        let start = self.tree.text.len();
        let case = self.tree.boxes[at as usize].case;
        cased(&self.raw, case, &mut self.tree.text);
        if self.put(at, start) && !self.reloaded && self.came[at as usize].is_some() {
            let node = &self.tree.nodes[at as usize];
            let told = match (node.role, node.control) {
                (Role::Written, None) if tells(self.reader.template, node) => Some(at),
                (Role::Part(part, _), control) => {
                    control.filter(|control| shows_value(self.tree, part, *control))
                }
                _ => None,
            };
            let told = told.filter(|_| node.shows).map(|at| (at, Event::Change));
            let told = told.filter(|told| self.pulses.last() != Some(told));
            self.pulses.extend(told);
        }
    }

    /// Gives node `at` the tree's text from `start` on. False if it's what it said before.
    fn put(&mut self, at: u32, start: usize) -> bool {
        let range = self.cut(start);
        let text = &self.tree.text[range.start as usize..range.end as usize];
        let was = self.came[at as usize].map(|was| was as usize);
        let node = &mut self.tree.nodes[at as usize];
        node.text = range;
        if let Some(was) = was
            && let before = &self.old.nodes[was]
            && before.text_version != 0
            && self.old.text[before.text.start as usize..before.text.end as usize] == *text
        {
            node.text_version = before.text_version;
            if let Some(lines) = &self.old.lines[was] {
                let wrapped = &mut self.tree.wrapped;
                let start = wrapped.len() as u32;
                wrapped.push_str(&self.old.wrapped[lines.start as usize..lines.end as usize]);
                self.tree.lines[at as usize] = Some(start..wrapped.len() as u32);
                let old_soft = &self.old.line_soft[was];
                let soft_start = self.tree.soft_breaks.len() as u32;
                self.tree.soft_breaks.extend_from_slice(
                    &self.old.soft_breaks[old_soft.start as usize..old_soft.end as usize],
                );
                self.tree.line_soft[at as usize] = soft_start..self.tree.soft_breaks.len() as u32;
            }
            return false;
        }
        node.text_version = next(self.texts);
        true
    }

    /// The range of the tree's text from `start` on, or none of it past what a range holds.
    fn cut(&mut self, start: usize) -> Range<u32> {
        let text = &mut self.tree.text;
        if !fits(text, "") {
            text.truncate(start);
        }
        start as u32..text.len() as u32
    }

    /// Makes the options of the drop-down that's open, over everything, if it's still there and has
    /// any.
    fn open(&mut self, open: Open) -> Option<Open> {
        let at = now(self.old, self.tree, open.node)?;
        let node = &self.tree.nodes[at as usize];
        let Widget::Choice { options, .. } = &node.widget else {
            return None;
        };
        if node.kind != Kind::Dropdown || options.is_empty() {
            return None;
        }
        let (count, id, ident, shows, item) = (
            options.len() as u32,
            node.from,
            node.ident,
            node.shows,
            node.item,
        );
        let template = self.reader.template;
        let from = template.node(id);
        // Reserve one node for the `OPTIONS` container itself.
        let used = self.tree.nodes.len().saturating_add(1);
        let room = MOST_NODES.saturating_sub(used) as u32;
        let built = count.min(room).min(u32::from(u16::MAX));
        if built < count {
            let name = from.name.as_deref().unwrap_or_default();
            self.warnings.once(codes::UI_TOO_MANY_NODES, name, |ui| {
                format!(
                    "UI `{ui}` has room for {built} of the {count} options of `{name}`: it holds \
                     at most {MOST_NODES} nodes"
                )
            });
        }
        if built == 0 {
            return None;
        }
        let above = Above {
            parent: None,
            ident,
            shows,
            control: Some(at),
            // Parts read only the item's place, never its list.
            item: item.map(|item| (0, item)),
            keyed: false,
            highlight: None,
        };
        let top = self.tree.nodes.len() as u32;
        self.part(&OPTIONS, id, from, at, &above);
        let inside = Above {
            parent: Some(top),
            ident: self.tree.nodes[top as usize].ident,
            ..above
        };
        for nth in 0..built {
            let option = PartNode {
                part: Part::Option,
                nth: nth as u16,
                ..LABEL
            };
            self.part(&option, id, from, at, &inside);
        }
        self.tree.nodes[top as usize].end = self.tree.nodes.len() as u32;
        Some(Open {
            node: at,
            lit: open.lit.min(built - 1),
            ..open
        })
    }

    /// Puts each highlight where it was, at the child it was at, whose states its nodes have.
    fn place_highlights(&mut self) {
        let (tree, old) = (&mut *self.tree, self.old);
        for at in 0..tree.highlights.len() {
            let top = tree.highlights[at].node;
            let Some(was) = self.came[top as usize] else {
                continue;
            };
            let Role::Highlight(was) = old.nodes[was as usize].role else {
                continue;
            };
            let was = old.highlights[was as usize];
            let child = was.child.and_then(|child| now(old, tree, child));
            let child = child.filter(|child| tree.nodes[*child as usize].kind.is_control());
            let highlight = &mut tree.highlights[at];
            (highlight.child, highlight.rect) = (child, was.rect);
            for node in top..tree.nodes[top as usize].end {
                tree.nodes[node as usize].control = child;
            }
        }
    }
}

/// Whether a node has a text of its own as its first child. A field's is among its parts.
fn labeled(from: &TemplateNode) -> bool {
    from.kind.is_control() && from.kind != Kind::Field && from.text.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{By, Input, UiEvent, UiValue, Way};
    use crate::testing::{Host, frame, library};
    use crate::ui::UiInstance;

    /// An open dropdown near `MOST_NODES` clamps `lit` and input bounds to the built options, and
    /// closes cleanly without creating an empty `OPTIONS` popup when zero options fit.
    #[test]
    fn truncated_open_dropdown_clamps_and_closes_when_full() {
        let library = library(
            "data { pad: [ { key: 0 } ] }
             focus: pick
             for one in pad { stack }
             dropdown pick { options: [\"A\", \"B\", \"C\", \"D\"]; choice: 3 }",
        );
        let file = library.file("test.ui").expect("loaded");
        let mut ui = UiInstance::new(&library, file, "test");
        let mut host = Host::default();

        // `cost(steps) = 1 (stack) + 4 (dropdown + 3 parts) = 5`, so `most = MOST_NODES - 5`.
        // With `MOST_NODES - 7` pad items: 65529 + 4 = 65533 nodes before `open()`, leaving room
        // for 1 `OPTIONS` container + 2 of the 4 options (`built = 2`).
        let mut pad = ui.list("pad");
        for key in 0..(MOST_NODES - 7) as u32 {
            pad.item(key);
        }
        drop(pad);
        frame(&library, &mut host, |frame| ui.update(frame, 0.0));
        assert_eq!(ui.0.tree.nodes.len(), MOST_NODES - 3);
        assert_eq!(ui.focused().map(|name| &**name), Some("pick"));

        // Opening starts with `lit = 3` (the current choice); the next rebuild truncates to 2
        // built options and clamps `lit` to `1`.
        frame(&library, &mut host, |frame| {
            ui.input(
                frame,
                Input::Confirm {
                    down: true,
                    by: By::Key,
                },
            );
        });
        assert!(ui.0.open.is_some());
        // Sending `Move(Down)` triggers `catch_up()` -> `rebuild()`, clamping `lit` to `1`, and
        // must not advance `lit` past the 2 built options.
        frame(&library, &mut host, |frame| {
            ui.input(
                frame,
                Input::Move {
                    way: Way::Down,
                    repeat: false,
                },
            );
        });
        assert_eq!(ui.0.tree.nodes.len(), MOST_NODES);
        assert_eq!(ui.0.open.map(|open| open.lit), Some(1));
        let warned = ui.warnings().any(|w| w.code == codes::UI_TOO_MANY_NODES);
        assert!(warned);

        // Wheel scrolling down also stays bounded by the built option count (`1`).
        frame(&library, &mut host, |frame| {
            ui.input(frame, Input::Wheel(Vec2::new(0.0, 600.0)));
        });
        assert_eq!(ui.0.open.map(|open| open.lit), Some(1));

        // Confirming picks the clamped option `1` and closes.
        let picked = frame(&library, &mut host, |frame| {
            ui.input(
                frame,
                Input::Confirm {
                    down: true,
                    by: By::Key,
                },
            )
        });
        assert_eq!(
            picked,
            Some(UiEvent::Changed("pick".into(), UiValue::Choice(1)))
        );
        assert_eq!(ui.0.open, None);

        // With `MOST_NODES - 5` pad items: 65531 + 4 = 65535 nodes (`MOST_NODES - 1`), leaving
        // room for 0 options once `OPTIONS` is accounted for. `open()` must return `None` and add
        // no `OPTIONS` node.
        let mut pad = ui.list("pad");
        for key in 0..(MOST_NODES - 5) as u32 {
            pad.item(key);
        }
        drop(pad);
        frame(&library, &mut host, |frame| ui.update(frame, 0.0));
        assert_eq!(ui.0.tree.nodes.len(), MOST_NODES - 1);

        frame(&library, &mut host, |frame| {
            ui.input(
                frame,
                Input::Confirm {
                    down: true,
                    by: By::Key,
                },
            );
        });
        frame(&library, &mut host, |frame| ui.update(frame, 0.0));
        assert_eq!(ui.0.open, None, "dropdown with 0 built options must close");
        assert_eq!(ui.0.tree.nodes.len(), MOST_NODES - 1);
        let nodes = &ui.0.tree.nodes;
        let popup = |n: &Node| matches!(n.role, Role::Part(Part::Options | Part::Option, _));
        assert!(!nodes.iter().any(popup));
    }
}
