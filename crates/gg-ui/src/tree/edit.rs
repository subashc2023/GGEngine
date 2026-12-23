//! Changes a built tree's nodes in place: what a rebind does, and what input has done.

use std::mem;

use super::{OptionFrom, Reader, Touched, Was, What, dragged, popup, shows_value, tells};
use crate::data::rewrite;
use crate::host::{Assets, Data, Device, Frame};
use crate::node::{Case, Dirty, Part, Role, States, Tree, Widget};
use crate::style::{Event, Sheet};
use crate::template::{Compiled, Values, cased};
use crate::ui::UiState;
use crate::widgets;

/// A control's states that the nodes in it share, and the data or its value gives.
const SHARED: States = States(States::DISABLED.0 | States::SELECTED.0 | States::ON.0);

/// The states that are a node's own flags.
const FLAGS: States = States(0xff00);

pub(super) struct Editor<'a> {
    reader: Reader<'a>,
    sheet: &'a Sheet,
    pub(super) tree: &'a mut Tree,
    pulses: &'a mut Vec<(u32, Event)>,
    texts: &'a mut u32,
    dirty: &'a mut Dirty,
    dragged: Option<u32>,
    /// Whether the UI is shown.
    shown: bool,
}

impl<'a> Editor<'a> {
    /// `compiled` is the UI's own, held so the UI can be lent.
    pub(super) fn new(ui: &'a mut UiState, compiled: &'a Compiled) -> Self {
        let dragged = dragged(ui);
        Self {
            reader: Reader {
                template: &compiled.template,
                model: &ui.model,
            },
            sheet: &compiled.sheet,
            tree: &mut ui.tree,
            pulses: &mut ui.pulses,
            texts: &mut ui.texts,
            dirty: &mut ui.dirty,
            dragged,
            shown: ui.shown,
        }
    }

    /// Works out again what reads a value that moved since the tree last followed the data. True if
    /// an `if` turned: the tree is to be built again, which does the rest.
    ///
    /// `prompts` says whether the host is to be asked for prompts' texts anyway.
    pub(super) fn follow(&mut self, frame: &mut Frame<'_>, mut prompts: bool) -> bool {
        let Reader { template, model } = self.reader;
        let since = self.tree.binds.seen;
        let mut shows = self.tree.binds.shown != self.shown;
        let mut options = false;
        for slot in 0..template.slots.len() as u16 {
            if model.moved(slot) <= since {
                continue;
            }
            let starts = &self.tree.binds.starts;
            for at in starts[slot as usize]..starts[slot as usize + 1] {
                let read = self.tree.binds.reads[at as usize];
                if let Some((field, item)) = read.of
                    && model.field_moved(slot, item, field) <= since
                {
                    continue;
                }
                match read.what {
                    What::Style => self.tree.nodes[read.at as usize].dirty |= Dirty::STYLE,
                    What::Text => {
                        if self.text(read.at) {
                            self.said(read.at);
                        }
                    }
                    What::Show => shows |= self.show(read.at),
                    What::States => self.states(read.at),
                    What::Widget => self.widget(read.at, frame.assets),
                    What::Option => options |= self.option(read.at),
                    What::Prompt => prompts = true,
                    What::Watch => self.watch(read.at),
                    What::Branch => {
                        let branch = self.tree.binds.branches[read.at as usize];
                        if template.flag(branch.test, model, branch.item) != branch.held {
                            return true;
                        }
                    }
                }
            }
        }
        self.answer(frame.assets);
        if options {
            self.show_options();
        }
        if prompts {
            self.prompts(frame.ambient.device, frame.assets);
        }
        if shows {
            self.reshow();
        }
        self.tree.binds.seen = model.clock();
        false
    }

    /// Shows the data's value again in each widget that the player changed, once it's answered.
    fn answer(&mut self, assets: &mut dyn Assets) {
        let mut at = 0;
        while let Some(touched) = self.tree.binds.touched.get(at).copied() {
            match self.answered(touched) {
                true => {
                    self.tree.binds.touched.remove(at);
                    self.widget(touched.node, assets);
                }
                false => at += 1,
            }
        }
    }

    fn answered(&self, touched: Touched) -> bool {
        let from = self.tree.nodes[touched.node as usize].from;
        let from = self.reader.template.node(from);
        self.dragged != Some(touched.node) && self.reader.answered(from, touched.since)
    }

    /// Whether the value that input changes of `node` is the data's.
    pub(super) fn bound(&self, node: u32) -> bool {
        let from = self.tree.nodes[node as usize].from;
        let template = self.reader.template;
        template.bound_value(template.node(from)).is_some()
    }

    /// Tells of the data that `at` watches, if it's another than it was.
    fn watch(&mut self, at: u32) {
        let node = &self.tree.nodes[at as usize];
        let Some(watched) = self.reader.template.node(node.from).watch else {
            return;
        };
        let binds = &mut self.tree.binds;
        let mark = self.reader.mark(watched, node.item, &mut binds.raw);
        if let Ok(found) = binds.watched.binary_search_by_key(&at, |(node, _)| *node)
            && mem::replace(&mut binds.watched[found].1, mark) != mark
        {
            self.pulse(at);
        }
    }

    /// Gives `at` what the data has it hold now.
    fn widget(&mut self, at: u32, assets: &mut dyn Assets) {
        let binds = &mut self.tree.binds;
        let players = binds.touched(at).is_some();
        let node = &mut self.tree.nodes[at as usize];
        let options = match &node.widget {
            Widget::Choice { options, .. } => options.clone(),
            _ => 0..0,
        };
        let was = Was {
            widget: &node.widget,
            players,
            since: binds.seen,
        };
        let from = self.reader.template.node(node.from);
        let name = &mut binds.raw;
        let is = (self.reader).widget(from, node.item, options, Some(&was), assets, name);
        if is == node.widget {
            return;
        }
        let was = mem::replace(&mut node.widget, is);
        let (kind, control) = (node.kind, node.control);
        *self.dirty |= match (&was, &node.widget) {
            (Widget::Image { natural: was, .. }, Widget::Image { natural, .. })
                if was != natural =>
            {
                Dirty::LAYOUT
            }
            _ => Dirty::PLACE,
        };
        if !changes(&was, &node.widget) {
            return;
        }
        self.states(at);
        self.chosen(at);
        let node = &self.tree.nodes[at as usize];
        if kind.is_control() || control.is_none() && tells(self.reader.template, node) {
            self.pulse(at);
        }
    }

    /// Has the parts that say what the stepper or drop-down `at` has chosen say it.
    pub(super) fn chosen(&mut self, at: u32) {
        let Widget::Choice { .. } = self.tree.nodes[at as usize].widget else {
            return;
        };
        for part in at + 1..self.tree.nodes[at as usize].end {
            let node = &self.tree.nodes[part as usize];
            if matches!(node.role, Role::Part(Part::Value, _)) && node.control == Some(at) {
                self.text(part);
            }
        }
    }

    /// Works out again the option at `at` of the tree's. True if it says something else.
    fn option(&mut self, at: u32) -> bool {
        let Tree {
            text,
            options,
            binds,
            ..
        } = &mut *self.tree;
        binds.raw.clear();
        self.reader
            .option(binds.options[at as usize], &mut binds.raw);
        let range = &mut options[at as usize];
        let old = range.start as usize..range.end as usize;
        if text[old.clone()] == *binds.raw || !fits(text, &binds.raw) {
            return false;
        }
        let new = rewrite(text, &mut binds.spare, &mut binds.dead, old, &binds.raw);
        *range = new.start as u32..new.end as u32;
        // A stepper is as wide as its widest option.
        *self.dirty |= Dirty::LAYOUT;
        true
    }

    /// Writes again each text that shows an option.
    fn show_options(&mut self) {
        for at in 0..self.tree.nodes.len() as u32 {
            let role = self.tree.nodes[at as usize].role;
            if let Role::Part(Part::Value | Part::Option, _) = role {
                self.text(at);
            }
        }
    }

    /// Asks the host what each prompt says.
    fn prompts(&mut self, device: Device, assets: &mut dyn Assets) {
        let Tree { nodes, binds, .. } = &mut *self.tree;
        binds.prompted.clear();
        for (node, said) in &mut binds.prompts {
            let start = binds.prompted.len() as u32;
            let node = &nodes[*node as usize];
            let Role::Part(part, nth) = node.role else {
                continue;
            };
            let of = (part, nth, self.reader.template.node(node.from));
            let (name, into) = (&mut binds.raw, &mut binds.prompted);
            (self.reader).prompt(of, node.item, device, assets, name, into);
            *said = start..binds.prompted.len() as u32;
        }
        for at in 0..self.tree.binds.prompts.len() {
            self.text(self.tree.binds.prompts[at].0);
        }
    }

    /// Writes again what `at` says, in its style's case. True if it says something else.
    pub(super) fn text(&mut self, at: u32) -> bool {
        let mut raw = mem::take(&mut self.tree.binds.raw);
        raw.clear();
        let changed = self.reader.says(self.tree, at, &mut raw) && {
            let case = self.tree.boxes[at as usize].case;
            match case {
                Case::AsWritten => self.put(at, &raw),
                _ => {
                    let mut text = mem::take(&mut self.tree.binds.cased);
                    text.clear();
                    cased(&raw, case, &mut text);
                    let changed = self.put(at, &text);
                    self.tree.binds.cased = text;
                    changed
                }
            }
        };
        self.tree.binds.raw = raw;
        changed
    }

    /// Gives `at` the text `text` as it's to draw. False if it has it.
    pub(super) fn put(&mut self, at: u32, text: &str) -> bool {
        let Tree {
            nodes,
            text: texts,
            binds,
            ..
        } = &mut *self.tree;
        let node = &mut nodes[at as usize];
        let old = node.text.start as usize..node.text.end as usize;
        if node.text_version != 0 && texts[old.clone()] == *text || !fits(texts, text) {
            return false;
        }
        let new = rewrite(texts, &mut binds.spare, &mut binds.dead, old, text);
        node.text = new.start as u32..new.end as u32;
        node.text_version = next(self.texts);
        *self.dirty |= Dirty::LAYOUT;
        true
    }

    /// Tells of the text of `at`, which changed: to itself outside every control, and to the
    /// control if it's what that shows as its value.
    fn said(&mut self, at: u32) {
        let node = &self.tree.nodes[at as usize];
        match (node.role, node.control) {
            (Role::Written, None) if tells(self.reader.template, node) => self.pulse(at),
            (Role::Part(part, _), Some(control)) if shows_value(self.tree, part, control) => {
                self.pulse(control);
            }
            _ => {}
        }
    }

    fn pulse(&mut self, at: u32) {
        let pulse = (at, Event::Change);
        if self.tree.nodes[at as usize].shows && self.pulses.last() != Some(&pulse) {
            self.pulses.push(pulse);
        }
    }

    /// Whether `at` was shown or hidden.
    fn show(&mut self, at: u32) -> bool {
        let node = &mut self.tree.nodes[at as usize];
        let from = self.reader.template.node(node.from);
        let visible = self.reader.flag(from.show, node.item).unwrap_or(true);
        if node.visible == visible {
            return false;
        }
        node.visible = visible;
        *self.dirty |= Dirty::LAYOUT;
        true
    }

    fn reshow(&mut self) {
        let nodes = &mut self.tree.nodes;
        for at in 0..nodes.len() {
            // An open drop-down's options are under no node, and go with the drop-down.
            let above = match nodes[at].role {
                Role::Part(Part::Options, _) => nodes[at].control,
                _ => nodes[at].parent,
            };
            let above = above.map_or(self.shown, |above| nodes[above as usize].shows);
            nodes[at].shows = above && nodes[at].visible;
        }
        self.tree.binds.shown = self.shown;
    }

    /// Gives `at` the states that the data and its value give it, and those that share them: its
    /// parts its flags too, and for a control the nodes in it the rest.
    pub(super) fn states(&mut self, at: u32) {
        let tree = &mut *self.tree;
        let node = &mut tree.nodes[at as usize];
        let (id, end, control) = (node.from, node.end, node.kind.is_control());
        let from = self.reader.template.node(id);
        let on = node.widget == Widget::Toggle { on: true };
        let own = (self.reader.states(from, node.item)).with(States::ON, on);
        node.disabled = own.has(States::DISABLED);
        let popup = match popup(tree).filter(|_| control) {
            Some(popup) if tree.nodes[popup as usize].control == Some(at) => {
                popup..tree.nodes.len() as u32
            }
            _ => 0..0,
        };
        let inside = match control || !widgets::parts(from.kind).is_empty() {
            true => at..end,
            false => at..at + 1,
        };
        for index in inside.chain(popup) {
            let node = &mut tree.nodes[index as usize];
            let mut takes = States::NONE;
            if index == at || node.from == id && matches!(node.role, Role::Part(..)) {
                takes |= FLAGS;
            }
            if control && node.control == Some(at) {
                takes |= SHARED;
            }
            let states = States(node.states.0 & !takes.0 | own.0 & takes.0);
            let changed = node.states.changed(states);
            node.states = states;
            if self.sheet.heeds(node.style) & changed != States::NONE {
                node.dirty |= Dirty::STYLE;
            }
        }
    }
}

/// Whether the value that a node's `change` is about isn't the same in `is` as in `was`.
pub(super) fn changes(was: &Widget, is: &Widget) -> bool {
    match (was, is) {
        (Widget::Bar { value: was }, Widget::Bar { value: is })
        | (Widget::Slider { value: was, .. }, Widget::Slider { value: is, .. }) => was != is,
        (Widget::Toggle { on: was }, Widget::Toggle { on: is }) => was != is,
        (Widget::Choice { choice: was, .. }, Widget::Choice { choice: is, .. }) => was != is,
        _ => false,
    }
}

/// The next text's version. It's never 0, which is no text's.
pub(super) fn next(texts: &mut u32) -> u32 {
    *texts = texts.checked_add(1).unwrap_or(1);
    *texts
}

/// Whether `more` still goes in `text`, whose ranges are of 32 bits.
pub(super) fn fits(text: &str, more: &str) -> bool {
    text.len() + more.len() <= u32::MAX as usize
}

impl Reader<'_> {
    /// Appends what an option says to `into`.
    pub(super) fn option(&self, from: OptionFrom, into: &mut String) {
        match from {
            OptionFrom::Text(expr, item) => self.template.write(expr, self.model, item, into),
            OptionFrom::Field { list, item, field } => {
                if let Data::Text(label) = self.model.field(list, item, field) {
                    into.push_str(label);
                }
            }
        }
    }
}
