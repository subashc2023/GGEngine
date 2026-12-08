//! For the tests of motion and input: a UI whose places are put by hand, and frames of it.
//!
//! It runs a frame's steps in [`UiInstance::update`](crate::UiInstance::update)'s order, but for
//! the data's and layout's. So these tests hold whatever the tree and layout do.

use gg_core::math::Vec2;

use crate::host::{Ambient, AssetKind, Device, Input, PadLook, Rect, UiEvent};
use crate::layout::{children, scroll_axis};
use crate::library::Library;
use crate::node::{Dirty, Life, Look, Part, Role, States, Tree, Widget};
use crate::testing::{Defaults, Host, NoFiles, frame, grow, library};
use crate::ui::UiState;
use crate::{input, motion, tree};

/// Styles that do nothing, for the kinds the library styles, so that its looks can change.
const PLAIN: &str = "
style button {}
style toggle {}
style slider {}
style stepper {}
style dropdown {}
style field {}
style scroll {}
style bar {}
";

pub(crate) struct Bench {
    pub(crate) ui: UiState,
    pub(crate) ambient: Ambient,
    library: Library,
    host: Host,
    /// Where layout puts nodes when it next runs.
    placed: Vec<(u32, Rect)>,
    /// Room for [`settle`]'s, so that a warm frame allocates only what motion and input do.
    off: Vec<(Vec2, Option<Rect>)>,
}

pub(crate) fn rect([x, y, width, height]: [f32; 4]) -> Rect {
    Rect {
        at: Vec2::new(x, y),
        size: Vec2::new(width, height),
    }
}

/// `text` with a plain style for each kind that it has none for.
fn whole(text: &str) -> String {
    let mut whole = text.to_owned();
    for style in PLAIN.lines() {
        let name = style.trim_end_matches("{}");
        if !text.contains(name) {
            whole.push('\n');
            whole.push_str(style);
        }
    }
    whole
}

impl Bench {
    /// The UI that `text` is, every node there already, and nowhere.
    pub(crate) fn new(text: &str) -> Self {
        let text = whole(text);
        let mut ui = grow(&text);
        ui.view = Vec2::new(1920.0, 1080.0);
        ui.came.resize(ui.tree.nodes.len(), None);
        ui.motions.take_up(&ui.tree, &ui.came);
        Self {
            ui,
            ambient: Ambient::default(),
            library: library(&text),
            host: Host::default(),
            placed: Vec::new(),
            off: Vec::new(),
        }
    }

    /// [`new`](Self::new) with each of `places` put, and a frame run.
    pub(crate) fn at(text: &str, places: &[(&str, [f32; 4])]) -> Self {
        let mut bench = Self::new(text);
        bench.put(places);
        bench.frame(0.0);
        bench.ui.sounds.clear();
        bench
    }

    pub(crate) fn node(&self, name: &str) -> u32 {
        let found = self.ui.find(name);
        found.unwrap_or_else(|_| panic!("a node `{name}`"))
    }

    /// Part `part` of the widget `name`, its `nth`.
    pub(crate) fn part(&self, name: &str, part: Part, nth: u16) -> u32 {
        let node = self.node(name);
        let nodes = &self.ui.tree.nodes;
        let inside = node..nodes[node as usize].end;
        let is = |at: &u32| nodes[*at as usize].role == Role::Part(part, nth);
        inside.into_iter().find(is).expect("the part")
    }

    /// Has the next frame's layout put each node there, in canvas units before scrolls.
    pub(crate) fn put(&mut self, places: &[(&str, [f32; 4])]) {
        for &(name, place) in places {
            self.put_node(self.node(name), place);
        }
    }

    pub(crate) fn put_node(&mut self, node: u32, place: [f32; 4]) {
        self.placed.push((node, rect(place)));
        self.ui.dirty |= Dirty::LAYOUT;
    }

    pub(crate) fn send(&mut self, sent: Input<'_>) -> Option<UiEvent> {
        let ui = &mut self.ui;
        frame(&self.library, &mut self.host, |frame| {
            input::apply(ui, frame, sent)
        })
    }

    /// A frame, `dt` seconds after the last.
    pub(crate) fn frame(&mut self, dt: f32) {
        let ui = &mut self.ui;
        ui.ambient = self.ambient;
        input::states(ui);
        let compiled = ui.compiled.clone();
        ui.style_all(&Defaults(&compiled.template));
        let moved = motion::step(ui, dt);
        ui.dirty |= moved;
        tree::sweep(ui);
        if ui.dirty.has(Dirty::LAYOUT) {
            for (was, base) in ui.tree.was.iter_mut().zip(&ui.tree.base) {
                *was = (base.size != Vec2::ZERO).then_some(*base);
            }
            for (node, place) in self.placed.drain(..) {
                ui.tree.base[node as usize] = place;
            }
            reach(&mut ui.tree);
        }
        motion::travel(ui, dt);
        settle(&mut ui.tree, &mut self.off);
        ui.dirty = Dirty::NONE;
    }

    /// `seconds` of frames, `rate` a second.
    pub(crate) fn run(&mut self, seconds: f32, rate: u32) {
        for _ in 0..(seconds * rate as f32).round() as u32 {
            self.frame(1.0 / rate as f32);
        }
    }

    /// Shows or hides the node `name`, as its `show` would, and all that's in it.
    pub(crate) fn show(&mut self, name: &str, shown: bool) {
        let node = self.node(name) as usize;
        let end = self.ui.tree.nodes[node].end as usize;
        for node in &mut self.ui.tree.nodes[node..end] {
            node.shows = shown;
        }
        self.ui.dirty |= Dirty::LAYOUT;
    }

    pub(crate) fn disable(&mut self, name: &str, disabled: bool) {
        let node = self.node(name) as usize;
        self.ui.tree.nodes[node].disabled = disabled;
    }

    /// Has `state` hold of the node `name` or not, as the data would.
    pub(crate) fn hold(&mut self, name: &str, state: States, holds: bool) {
        let node = self.node(name) as usize;
        let node = &mut self.ui.tree.nodes[node];
        node.states = node.states.with(state, holds);
        node.dirty |= Dirty::STYLE;
    }

    /// Code moves the focus to the node `name`.
    pub(crate) fn focus(&mut self, name: &str) {
        let node = self.node(name);
        input::focus(&mut self.ui, node, false);
    }

    pub(crate) fn pad(&mut self) {
        self.ambient.device = Device::Pad(PadLook::Xbox);
    }

    pub(crate) fn focused(&self) -> Option<&str> {
        Some(self.ui.name_of(self.ui.focus?)?)
    }

    pub(crate) fn states(&self, name: &str) -> States {
        self.ui.tree.nodes[self.node(name) as usize].states
    }

    /// What the node `name` shows.
    pub(crate) fn shown(&self, name: &str) -> &Look {
        &self.ui.tree.shown[self.node(name) as usize]
    }

    pub(crate) fn life(&self, name: &str) -> Life {
        self.ui.tree.nodes[self.node(name) as usize].life
    }

    pub(crate) fn widget(&mut self, name: &str) -> &mut Widget {
        let node = self.node(name) as usize;
        &mut self.ui.tree.nodes[node].widget
    }

    /// The names of the sounds asked for since the last call.
    pub(crate) fn sounds(&mut self) -> Vec<String> {
        let names = self.ui.compiled.sheet.names.iter();
        let names: Vec<_> = names
            .filter(|(kind, _)| *kind == AssetKind::Sound)
            .collect();
        let asked = self.ui.sounds.drain(..);
        asked.map(|id| names[id.0 as usize].1.to_string()).collect()
    }

    /// Loads `text` in place of the file, and builds the tree again from it.
    pub(crate) fn rebuild(&mut self, text: &str) {
        if let Err(found) = self.library.load("test.ui", &whole(text), &mut NoFiles) {
            panic!("{found:?}");
        }
        self.build();
    }

    /// Builds the tree again, as the next frame does after a drop-down opens.
    pub(crate) fn build(&mut self) {
        let ui = &mut self.ui;
        frame(&self.library, &mut self.host, |frame| ui.rebuild(frame));
    }
}

/// How far each scroll goes, as layout has it: how far its children reach past its room.
fn reach(tree: &mut Tree) {
    for at in 0..tree.nodes.len() {
        let Some(axis) = scroll_axis(&tree.nodes[at]) else {
            continue;
        };
        let room = tree.base[at].inside(tree.boxes[at].padding);
        let shown = children(&tree.nodes, at).filter(|&child| tree.nodes[child].shows);
        let written = shown.filter(|&child| tree.nodes[child].role == Role::Written);
        let end = written.fold(0.0, |end: f32, child| {
            end.max(tree.base[child].end()[axis] + tree.boxes[child].margin[axis + 2])
        });
        if let Widget::Scroll { most, .. } = &mut tree.nodes[at].widget {
            *most = (end - room.end()[axis]).max(0.0);
        }
    }
}

/// Where each node draws: its place less its scrolls, with its glides and offsets.
fn settle(tree: &mut Tree, off: &mut Vec<(Vec2, Option<Rect>)>) {
    off.clear();
    for at in 0..tree.nodes.len() {
        let parent = tree.nodes[at].parent.map(|parent| parent as usize);
        let (moved, clip) = parent.map_or((Vec2::ZERO, None), |parent| off[parent]);
        let moved = moved + tree.glide[at] + tree.shown[at].offset;
        let mut rect = tree.base[at];
        rect.at += moved;
        (tree.rects[at], tree.clips[at]) = (rect, clip);
        let room = rect.inside(tree.boxes[at].padding);
        let clip = match (tree.boxes[at].clips, clip) {
            (false, clip) => clip,
            (true, None) => Some(room),
            (true, Some(clip)) => Some(room.within(clip)),
        };
        let mut inside = moved;
        if let Widget::Scroll { axis, at, .. } = tree.nodes[at].widget {
            inside[axis] -= at;
        }
        off.push((inside, clip));
    }
}
