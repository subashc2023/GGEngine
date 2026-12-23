//! For unit tests: a host that draws nothing, and trees of a file's nodes without a rebuild.
//!
//! [`grow`] makes the tree a first rebuild would, from the data's defaults, with no thought for
//! speed. So layout, paint, motion and input are tested on real files before and apart from
//! [`tree::rebuild`](crate::tree::rebuild).

use std::ops::Range;

use gg_core::math::Vec2;

use crate::host::{
    Ambient, Assets, Data, Device, FontId, Frame, ImageId, Key, Legend, Measure, Prompt, SoundId,
    Source,
};
use crate::library::Library;
use crate::node::{
    Box_, Dirty, Highlight, Kind, Life, Look, Measured, Node, Part, Role, States, Tree, Widget,
    hash, mix, write_key,
};
use crate::style::StyleId;
use crate::template::{Does, ExprId, Holds, Options, Step, Template, TemplateId, Values, cased};
use crate::ui::{UiInstance, UiState};
use crate::widgets::{self, PartNode};

/// A host whose letters are all half an em wide, and whose handles are the order names came in.
#[derive(Debug, Default)]
pub(crate) struct Host {
    pub(crate) fonts: Vec<String>,
    pub(crate) images: Vec<String>,
    pub(crate) sounds: Vec<String>,
    /// How many texts were measured or wrapped.
    pub(crate) measured: usize,
}

fn place(names: &mut Vec<String>, name: &str) -> u32 {
    let found = names.iter().position(|known| known == name);
    found.unwrap_or_else(|| {
        names.push(name.to_owned());
        names.len() - 1
    }) as u32
}

impl Assets for Host {
    /// From 1, because 0 is the host's own.
    fn font(&mut self, name: &str) -> Option<FontId> {
        Some(FontId(place(&mut self.fonts, name) + 1))
    }

    /// Each 64 by 32 pixels. A name that starts with `no` doesn't load.
    fn image(&mut self, name: &str) -> Option<(ImageId, Vec2)> {
        let loads = !name.starts_with("no");
        loads.then(|| {
            (
                ImageId(place(&mut self.images, name)),
                Vec2::new(64.0, 32.0),
            )
        })
    }

    fn sound(&mut self, name: &str) -> Option<SoundId> {
        Some(SoundId(place(&mut self.sounds, name)))
    }

    /// It has pictures of the actions whose names start with `drawn`.
    fn prompt(&mut self, prompt: Prompt<'_>, device: Device, into: &mut String) -> Legend {
        into.push_str(match device {
            Device::Keys => "key ",
            Device::Pad(_) => "pad ",
        });
        match prompt {
            Prompt::Control(control) => into.push_str(&format!("{control:?}")),
            Prompt::Move { wasd: true } => into.push_str("Move(wasd)"),
            Prompt::Move { wasd: false } => into.push_str("Move"),
            Prompt::Action(action) => into.push_str(action),
        }
        match prompt {
            Prompt::Action(action) if action.starts_with("drawn") => Legend::Pictures,
            _ => Legend::Words,
        }
    }
}

impl Measure for Host {
    fn measure(&mut self, text: &str, _font: FontId, size: f32, tracking: f32, line: f32) -> Vec2 {
        self.measured += 1;
        let advance = 0.5 + tracking;
        let widest = text.split('\n').map(|line| line.chars().count()).max();
        let lines = text.split('\n').count() as f32;
        let line = if line == 0.0 { 1.2 } else { line };
        let height = 1.2 + (lines - 1.0) * line;
        Vec2::new(widest.unwrap_or_default() as f32 * advance, height) * size
    }

    fn wrap(
        &mut self,
        text: &str,
        _font: FontId,
        size: f32,
        tracking: f32,
        width: f32,
        into: &mut String,
    ) {
        self.measured += 1;
        let advance = (0.5 + tracking) * size;
        let mut across = 0.0;
        for (at, word) in text.split(' ').enumerate() {
            let wide = word.chars().count() as f32 * advance;
            if at > 0 {
                let fits = across + advance + wide <= width;
                into.push(if fits { ' ' } else { '\n' });
                across = if fits { across + advance } else { 0.0 };
            }
            into.push_str(word);
            across += wide;
        }
    }

    fn caret(&mut self, text: &str, _font: FontId, size: f32, tracking: f32, at: usize) -> f32 {
        text[..at].chars().count() as f32 * (0.5 + tracking) * size
    }

    fn byte_at(&mut self, text: &str, _font: FontId, size: f32, tracking: f32, x: f32) -> usize {
        let place = (x / ((0.5 + tracking) * size)).round().max(0.0) as usize;
        text.char_indices()
            .nth(place)
            .map_or(text.len(), |(at, _)| at)
    }

    /// Text whose first letter is Hebrew's or Arabic's runs right to left.
    fn right_to_left(&mut self, text: &str) -> bool {
        let first = text.chars().find(|c| c.is_alphabetic());
        first.is_some_and(|c| ('\u{590}'..='\u{8ff}').contains(&c))
    }
}

/// Reads no file.
pub(crate) struct NoFiles;

impl Source for NoFiles {
    fn read(&mut self, _path: &str) -> Result<String, String> {
        Err("tests have no files".to_owned())
    }
}

/// A frame of a view 1,920 canvas units across, at a pixel each, lent to `run`.
pub(crate) fn frame<R>(
    library: &Library,
    host: &mut Host,
    run: impl FnOnce(&mut Frame<'_>) -> R,
) -> R {
    let mut measure = Host::default();
    let answer = run(&mut Frame {
        library,
        measure: &mut measure,
        assets: host,
        ambient: Ambient::default(),
        view: Vec2::new(1920.0, 1080.0),
        pixel: 1.0,
    });
    host.measured += measure.measured;
    answer
}

/// A library with `text` loaded as `test.ui`.
///
/// # Panics
///
/// With every diagnostic, if `text` has a fault.
pub(crate) fn library(text: &str) -> Library {
    let mut library = Library::new();
    if let Err(found) = library.load("test.ui", text, &mut NoFiles) {
        let found: Vec<String> = found.iter().map(ToString::to_string).collect();
        panic!("{}", found.join("\n"));
    }
    library
}

/// The UI that `text` is, as its first rebuild makes it: every list its sample items, every node
/// styled for the states its file gives it, nothing laid out.
pub(crate) fn grow(text: &str) -> UiState {
    let library = library(text);
    let file = library.file("test.ui").expect("just loaded");
    let mut ui = UiInstance::new(&library, file, "test").0;
    let mut host = Host::default();
    let compiled = ui.compiled.clone();
    ui.handles.find(&compiled.sheet, &mut host);
    let mut growing = Growing {
        ui: &mut ui,
        host: &mut host,
        template: &compiled.template,
    };
    growing.steps(0..compiled.template.steps.len() as u32, &Above::default());
    let tree = &mut ui.tree;
    for (at, node) in tree.nodes.iter().enumerate() {
        tree.by_ident.insert(node.ident, at as u32);
        if let Some(name) = &node.name {
            tree.by_name.insert(hash(name), at as u32);
        }
    }
    ui.stale = false;
    ui.style_all(&Defaults(&compiled.template));
    ui.tree.shown.clone_from(&ui.tree.target);
    ui
}

/// The data as a file declares it.
pub(crate) struct Defaults<'a>(pub(crate) &'a Template);

impl Values for Defaults<'_> {
    fn slot(&self, slot: u16) -> Data<'_> {
        match &self.0.slots[slot as usize].holds {
            Holds::One(value) => value.data(),
            Holds::List(_) => Data::Number(0.0),
        }
    }

    fn field(&self, list: u16, item: u32, field: u16) -> Data<'_> {
        match &self.0.slots[list as usize].holds {
            Holds::List(list) => list.items[item as usize].1[field as usize].data(),
            Holds::One(value) => value.data(),
        }
    }

    fn count(&self, list: u16) -> u32 {
        match &self.0.slots[list as usize].holds {
            Holds::List(list) => list.starts().len() as u32,
            Holds::One(value) => panic!("no list: {value:?}"),
        }
    }

    fn key(&self, list: u16, item: u32) -> Key<'_> {
        match &self.0.slots[list as usize].holds {
            Holds::List(list) => match list.items[item as usize].0.data() {
                Data::Text(name) => Key::Name(name),
                Data::Number(number) => Key::Number(number as u64),
                other => panic!("a key: {other:?}"),
            },
            Holds::One(value) => panic!("no list: {value:?}"),
        }
    }
}

/// What nodes grow under.
#[derive(Clone, Copy)]
struct Above {
    parent: Option<u32>,
    ident: u64,
    shows: bool,
    control: Option<u32>,
    /// The list and the item a `for` is at.
    item: Option<(u16, u32)>,
    /// Whether the nodes are the `for`'s own, whose identities take its key.
    keyed: bool,
    highlight: Option<u16>,
}

impl Default for Above {
    fn default() -> Self {
        Self {
            parent: None,
            ident: 0,
            shows: true,
            control: None,
            item: None,
            keyed: false,
            highlight: None,
        }
    }
}

struct Growing<'a> {
    ui: &'a mut UiState,
    host: &'a mut Host,
    template: &'a Template,
}

impl Growing<'_> {
    fn steps(&mut self, range: Range<u32>, above: &Above) {
        let mut at = range.start;
        while at < range.end {
            let step = &self.template.steps[at as usize];
            match step {
                Step::Node(_) => self.node(at, above),
                Step::For { list, end } => {
                    let Holds::List(items) = &self.template.slots[*list as usize].holds else {
                        panic!("slot {list} is no list");
                    };
                    for item in 0..items.starts().len() as u32 {
                        let above = Above {
                            item: Some((*list, item)),
                            keyed: true,
                            ..*above
                        };
                        self.steps(at + 1..*end, &above);
                    }
                }
                Step::If { test, other, end } => {
                    let values = Defaults(self.template);
                    let item = above.item.map(|(_, item)| item);
                    match self.template.flag(*test, &values, item) {
                        true => self.steps(at + 1..*other, above),
                        false => self.steps(*other..*end, above),
                    }
                }
                Step::Highlight { follows, end } => {
                    let highlight = self.ui.tree.highlights.len() as u16;
                    self.ui.tree.highlights.push(Highlight {
                        node: self.ui.tree.nodes.len() as u32,
                        of: above.parent.expect("a container"),
                        follows: *follows,
                        child: None,
                        rect: crate::Rect::default(),
                    });
                    let above = Above {
                        highlight: Some(highlight),
                        ..*above
                    };
                    self.steps(at + 1..*end, &above);
                }
            }
            at = step.end();
        }
    }

    fn says(&mut self, expr: Option<ExprId>, item: Option<u32>) -> String {
        let mut text = String::new();
        if let Some(expr) = expr {
            (self.template).write(expr, &Defaults(self.template), item, &mut text);
        }
        text
    }

    fn node(&mut self, at: u32, above: &Above) {
        let template = self.template;
        let values = Defaults(template);
        let from = template.node(TemplateId(at));
        let item = above.item.map(|(_, item)| item);
        let flag = |expr: Option<ExprId>| expr.map(|expr| template.flag(expr, &values, item));
        let mut key = String::new();
        if let Some((list, item)) = above.item {
            write_key(values.key(list, item), &mut key);
        }
        let mut ident = mix(above.ident, from.mark);
        if above.keyed {
            ident = mix(ident, hash(&key));
        }
        let name = from.name.as_ref().map(|name| match key.is_empty() {
            true => name.clone(),
            false => format!("{name}:{key}").into(),
        });
        let widget = self.widget(&from.does, item);
        let place = self.ui.tree.nodes.len() as u32;
        let control = if from.kind.is_control() {
            Some(place)
        } else {
            above.control
        };
        let mut states = States::KEYS;
        for (state, expr) in &template.flags[from.flags.start as usize..from.flags.end as usize] {
            states = states.with(*state, template.flag(*expr, &values, item));
        }
        if from.kind.is_control() {
            let disabled = flag(from.disabled).unwrap_or_default();
            states = states
                .with(States::DISABLED, disabled)
                .with(States::SELECTED, flag(from.selected).unwrap_or_default())
                .with(States::ON, widget == Widget::Toggle { on: true });
        } else if let Some(control) = control {
            let own = States(0x00ff);
            states |= self.ui.tree.nodes[control as usize].states & own;
        }
        let visible = flag(from.show).unwrap_or(true);
        let shows = above.shows && visible;
        let text = match from.kind {
            Kind::Text => self.says(from.text, item),
            _ => String::new(),
        };
        let node = self.push(Node {
            ident,
            kind: from.kind,
            role: above.highlight.map_or(Role::Written, Role::Highlight),
            name,
            parent: above.parent,
            end: 0,
            control,
            from: TemplateId(at),
            item,
            style: from.style,
            states,
            visible,
            keeps_room: from.keeps_room,
            shows,
            disabled: states.has(States::DISABLED),
            aside: from.stands,
            text: 0..0,
            text_version: 0,
            dirty: Dirty::ALL,
            life: if visible { Life::Alive } else { Life::Gone },
            widget,
        });
        self.put_text(node, &text);
        let inside = Above {
            parent: Some(node),
            ident,
            shows,
            control,
            keyed: false,
            highlight: None,
            ..*above
        };
        if from.kind.is_control() && from.kind != Kind::Field && from.text.is_some() {
            let label = PartNode {
                part: Part::Label,
                nth: 0,
                kind: Kind::Text,
                says: "",
                inside: &[],
            };
            self.part(&label, TemplateId(at), &inside);
        }
        if from.parts_first {
            self.parts(TemplateId(at), &inside);
        }
        self.steps(at + 1..from.end, &inside);
        if !from.parts_first {
            self.parts(TemplateId(at), &inside);
        }
        self.ui.tree.nodes[node as usize].end = self.ui.tree.nodes.len() as u32;
    }

    fn parts(&mut self, from: TemplateId, above: &Above) {
        for part in widgets::parts(self.template.node(from).kind) {
            self.part(part, from, above);
        }
    }

    fn part(&mut self, part: &PartNode, from: TemplateId, above: &Above) {
        let written = self.template.node(from);
        let item = above.item.map(|(_, item)| item);
        let text = match (part.part, &written.does) {
            (Part::Label, _) => self.says(written.text, item),
            (Part::Hint, Does::Field { hint, .. }) => self.says(*hint, item),
            (Part::Value, Does::Choice { text, .. }) if text.is_some() => self.says(*text, item),
            (Part::Value, _) => self.chosen(above.control),
            (Part::Cap, Does::Control(expr) | Does::Action(expr)) => {
                let named = self.says(Some(*expr), item);
                let prompt = match written.does {
                    Does::Action(_) => Prompt::Action(&named),
                    _ => Prompt::control(&named, self.template.wasd).expect("a control"),
                };
                let mut text = String::new();
                let _ = self.host.prompt(prompt, Device::Keys, &mut text);
                text
            }
            _ => part.says.to_owned(),
        };
        let control = above.control.or(above.parent).expect("a widget");
        let holds = &self.ui.tree.nodes[control as usize].widget;
        let widget = match part.kind {
            _ if widgets::shares(written.kind, part.part) => {
                Widget::Share(widgets::share(holds).expect("a share"))
            }
            Kind::Text => Widget::Text {
                wrap: false,
                most: 0,
                reveal: None,
            },
            _ => Widget::None,
        };
        // A part has its widget's states, its flags too.
        let mut owner = above.parent.expect("a widget");
        while self.ui.tree.nodes[owner as usize].role != Role::Written {
            owner = self.ui.tree.nodes[owner as usize].parent.expect("a widget");
        }
        let style = match part.part {
            Part::Own => StyleId::PLAIN,
            part => self.ui.compiled.sheet.part(written.style, part),
        };
        let mark = mix(part.part as u64 + 1, u64::from(part.nth));
        let ident = mix(above.ident, mark);
        let node = self.push(Node {
            ident,
            kind: part.kind,
            role: Role::Part(part.part, part.nth),
            name: None,
            parent: above.parent,
            end: 0,
            control: above.control,
            from,
            item,
            style,
            states: self.ui.tree.nodes[owner as usize].states,
            visible: true,
            keeps_room: false,
            shows: above.shows,
            disabled: false,
            aside: false,
            text: 0..0,
            text_version: 0,
            dirty: Dirty::ALL,
            life: Life::Alive,
            widget,
        });
        self.put_text(node, &text);
        let inside = Above {
            parent: Some(node),
            ident,
            ..*above
        };
        for part in part.inside {
            self.part(part, from, &inside);
        }
        self.ui.tree.nodes[node as usize].end = self.ui.tree.nodes.len() as u32;
    }

    /// What the stepper or drop-down `control` has chosen.
    fn chosen(&self, control: Option<u32>) -> String {
        let tree = &self.ui.tree;
        let control = &tree.nodes[control.expect("a widget") as usize];
        let Widget::Choice { options, choice } = &control.widget else {
            return String::new();
        };
        let options = &tree.options[options.start as usize..options.end as usize];
        options
            .get(*choice as usize)
            .map_or_else(String::new, |text| {
                tree.text[text.start as usize..text.end as usize].to_owned()
            })
    }

    fn widget(&mut self, does: &Does, item: Option<u32>) -> Widget {
        let template = self.template;
        let values = Defaults(template);
        let number = |expr: &Option<ExprId>, default: f32| {
            expr.map_or(default, |expr| template.number(expr, &values, item) as f32)
        };
        match does {
            Does::Nothing => Widget::None,
            Does::Text {
                wrap,
                lines,
                reveal,
            } => Widget::Text {
                wrap: *wrap,
                most: *lines,
                reveal: reveal.map(|reveal| template.number(reveal, &values, item) as u32),
            },
            Does::Image { source, fit, mask } => {
                let name = self.says(Some(*source), item);
                let found = self.host.image(&name);
                Widget::Image {
                    image: found.map(|(image, _)| image),
                    natural: found.map_or(Vec2::ZERO, |(_, size)| size),
                    fit: *fit,
                    mask: *mask,
                }
            }
            Does::Bar { value, max } => Widget::Bar {
                value: (number(&Some(*value), 0.0) / number(max, 1.0)).clamp(0.0, 1.0),
            },
            Does::Scroll { across, fade, at } => Widget::Scroll {
                axis: usize::from(!across),
                at: number(at, 0.0),
                to: number(at, 0.0),
                most: 0.0,
                fade: *fade,
            },
            Does::Slider {
                value,
                min,
                max,
                step,
                by_code,
            } => {
                let (min, max) = (number(min, 0.0), number(max, 1.0));
                Widget::Slider {
                    min,
                    max,
                    step: number(step, 0.0),
                    value: number(value, min).clamp(min, max),
                    by_code: *by_code,
                }
            }
            Does::Toggle { on } => Widget::Toggle {
                on: on.is_some_and(|on| template.flag(on, &values, item)),
            },
            Does::Choice {
                options, choice, ..
            } => {
                let texts: Vec<String> = match options {
                    Options::None => Vec::new(),
                    Options::Texts(range) => {
                        let options = &template.options[range.start as usize..range.end as usize];
                        options
                            .iter()
                            .map(|&text| self.says(Some(text), item))
                            .collect()
                    }
                    Options::List { list, field } => {
                        let Holds::List(items) = &template.slots[*list as usize].holds else {
                            panic!("slot {list} is no list");
                        };
                        let count = items.starts().len() as u32;
                        let label = |item| match values.field(*list, item, *field) {
                            Data::Text(label) => label.to_owned(),
                            other => panic!("a label: {other:?}"),
                        };
                        (0..count).map(label).collect()
                    }
                };
                let start = self.ui.tree.options.len() as u32;
                for text in texts {
                    let text = self.keep(&text);
                    self.ui.tree.options.push(text);
                }
                Widget::Choice {
                    options: start..self.ui.tree.options.len() as u32,
                    choice: number(choice, 0.0) as u32,
                }
            }
            Does::Field { most, .. } => Widget::Field {
                most: *most,
                caret: 0,
                from: 0,
                scroll: 0.0,
            },
            Does::Control(_) | Does::Action(_) => Widget::Prompt,
        }
    }

    fn keep(&mut self, text: &str) -> Range<u32> {
        let start = self.ui.tree.text.len() as u32;
        self.ui.tree.text.push_str(text);
        start..self.ui.tree.text.len() as u32
    }

    fn push(&mut self, node: Node) -> u32 {
        let tree = &mut self.ui.tree;
        let Tree {
            nodes,
            target,
            shown,
            boxes,
            base,
            was,
            glide,
            rects,
            clips,
            scales,
            opacities,
            lines,
            line_soft,
            measured,
            ..
        } = tree;
        boxes.push(Box_::of(node.kind));
        nodes.push(node);
        target.push(Look::default());
        shown.push(Look::default());
        base.push(crate::Rect::default());
        was.push(None);
        glide.push(Vec2::ZERO);
        rects.push(crate::Rect::default());
        clips.push(None);
        scales.push(1.0);
        opacities.push(1.0);
        lines.push(None);
        line_soft.push(0..0);
        measured.push(Measured::default());
        nodes.len() as u32 - 1
    }

    /// Gives `node` its text in its style's case.
    fn put_text(&mut self, node: u32, text: &str) {
        let compiled = self.ui.compiled.clone();
        let styling = crate::style::Styling {
            sheet: &compiled.sheet,
            handles: &self.ui.handles,
            ambient: &Ambient::default(),
        };
        let at = node as usize;
        let (kind, style, states) = {
            let node = &self.ui.tree.nodes[at];
            (node.kind, node.style, node.states)
        };
        let (_, boxed) = styling.resolve(kind, style, &[], states);
        let mut written = String::new();
        cased(text, boxed.case, &mut written);
        let text = self.keep(&written);
        self.ui.texts += 1;
        let node = &mut self.ui.tree.nodes[at];
        (node.text, node.text_version) = (text, self.ui.texts);
    }
}
