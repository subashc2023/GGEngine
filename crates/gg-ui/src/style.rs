//! Styles compiled: a file's [`Sheet`], and what a style gives for the states that hold.
//!
//! A compiled style is a list of layers from the weakest to the strongest: its ancestors' and its
//! own properties, the oldest first, then their state blocks by the state's strength. Resolving
//! applies the layers whose states hold, in order, so the last to set a property wins. It allocates
//! nothing.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gg_core::math::Vec2;

use crate::ast::{Assign, Block, BlockKind, Part as ValuePart, StyleBody, What};
use crate::codes;
use crate::diag::{Diags, Span, Text, brief, nearest, suggest};
use crate::elsewhere;
use crate::host::{Ambient, AssetKind, Assets, FontId, ImageId, SoundId};
use crate::library::Linked;
use crate::node::{Box_, Going, Kind, Look, Part, States};
use crate::template;
use crate::theme::{self, Tokens};
use crate::value::{
    self, Curve, Flat, Lit, Motion, NameId, Names, Parts, Prop, Props, Refusal, Set, Value,
};

/// How many styles a style may extend, one through another.
const MOST_PARENTS: usize = 16;

/// A sheet's most layers. A style has its ancestors' too, so a small file could ask for gigabytes.
const MOST_LAYERS: usize = 100_000;

/// The token that gives the property's default, for the three that the theme has.
const PLAIN: [(Prop, &str); 3] = [
    (Prop::TextFont, "font.body"),
    (Prop::TextSize, "type.body"),
    (Prop::TextColor, "color.text"),
];

/// The token that gives [`Sheet::slide`].
const SLIDE: &str = "motion.slide";

/// An `enter`, a `leave` or a `pulse` without a `motion`.
const DEFAULT_MOTION: Motion = Motion::Ease {
    seconds: 0.2,
    curve: Curve::Smooth,
};

/// A `loop` without a `period`, in seconds.
const DEFAULT_PERIOD: f32 = 2.0;

/// A style of a [`Sheet`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct StyleId(pub(crate) u32);

impl StyleId {
    /// The style that sets nothing, which every sheet has.
    pub(crate) const PLAIN: Self = Self(0);
}

/// The styles that a file's nodes use, with the run's theme in them.
#[derive(Debug, Default)]
pub(crate) struct Sheet {
    styles: Vec<Style>,
    layers: Vec<Layer>,
    sets: Vec<Set>,
    moves: Vec<(Moved, Motion)>,
    /// `None` for a cue that's to be silent.
    sounds: Vec<(Cue, Option<NameId>)>,
    /// The fonts, images and sounds the file and its styles name.
    pub(crate) names: Vec<(AssetKind, Arc<str>)>,
    /// The file's flags. Flag `i`'s state is [`States::flag`]`(i)`.
    pub(crate) flags: Vec<Arc<str>>,
    /// The theme's default look of text: its font, size and color.
    plain: Vec<Set>,
    /// The theme's `motion.slide`: how highlights go, and a scroll whose style doesn't say.
    slide: Motion,
}

#[derive(Clone, Debug, Default)]
struct Style {
    /// As its file writes it: its base's, for what a node writes itself. Empty for
    /// [`StyleId::PLAIN`].
    name: Arc<str>,
    /// Weakest first, its ancestors' among them.
    layers: Range<u32>,
    /// What a node writes itself, over every layer.
    own: Range<u32>,
    /// The style named, for one with `own`. The two share their layers.
    base: Option<StyleId>,
    /// The states that change what it gives.
    heeds: States,
    enter: Option<Shift>,
    leave: Option<Shift>,
    looped: Option<Shift>,
    /// By [`Event`].
    pulses: [Option<Shift>; 4],
    /// By [`Part`]. [`StyleId::PLAIN`] for a part it doesn't style.
    parts: [StyleId; Part::ALL.len()],
    /// How many styles it extends.
    parents: usize,
}

/// What a style gives while all of `needs` hold.
#[derive(Clone, Debug, Default)]
struct Layer {
    needs: States,
    sets: Range<u32>,
    moves: Range<u32>,
    sounds: Range<u32>,
}

/// What a `transition` moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// Every property: `transition`. Not a place.
    All,
    /// Where layout puts the node: `transition.place`.
    Place,
    One(Prop),
}

/// What a `pulse` answers, and a sound but for `back`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Event {
    Press,
    /// Its control's value changed. On a node outside every control, its text or value did.
    Change,
    Focus,
    /// Its control refused: a step past an end, a press while disabled.
    Deny,
}

const EVENTS: [(&str, Event); 4] = [
    ("press", Event::Press),
    ("change", Event::Change),
    ("focus", Event::Focus),
    ("deny", Event::Deny),
];

/// What a `sound` property is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Cue {
    Focus,
    Press,
    Change,
    Back,
    Deny,
}

const CUES: [(&str, Cue); 5] = [
    ("sound.focus", Cue::Focus),
    ("sound.press", Cue::Press),
    ("sound.change", Cue::Change),
    ("sound.back", Cue::Back),
    ("sound.deny", Cue::Deny),
];

/// An `enter`, `leave`, `pulse` or `loop` block: values that a node comes from or goes to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Shift {
    sets: Range<u32>,
    /// The properties it has.
    pub(crate) props: Props,
    /// How it moves. A `loop` eases both ways by its period instead.
    pub(crate) motion: Motion,
    /// How long a pulse's band of light takes to cross, in seconds. 0 for none.
    pub(crate) sweep: f32,
    /// How long a loop takes there and back, in seconds.
    pub(crate) period: f32,
}

impl Sheet {
    fn style(&self, style: StyleId) -> &Style {
        &self.styles[style.0 as usize]
    }

    /// The layers of `style` that hold in `states`, strongest last.
    fn holding(
        &self,
        style: &Style,
        states: States,
    ) -> impl DoubleEndedIterator<Item = &Layer> + use<'_> {
        let layers = &self.layers[range(&style.layers)];
        layers.iter().filter(move |layer| states.has(layer.needs))
    }

    /// The name its file gives `style`. Empty for what no style gives.
    pub(crate) fn name(&self, style: StyleId) -> &str {
        &self.style(style).name
    }

    /// The states that change what `style` gives. A change of any other needs no new look.
    pub(crate) fn heeds(&self, style: StyleId) -> States {
        self.style(style).heeds
    }

    /// The style of a widget's `part`, from the `part` blocks of `style` and those it extends.
    pub(crate) fn part(&self, style: StyleId, part: Part) -> StyleId {
        self.style(style).parts[part as usize]
    }

    pub(crate) fn enter(&self, style: StyleId) -> Option<&Shift> {
        self.style(style).enter.as_ref()
    }

    pub(crate) fn leave(&self, style: StyleId) -> Option<&Shift> {
        self.style(style).leave.as_ref()
    }

    pub(crate) fn looped(&self, style: StyleId) -> Option<&Shift> {
        self.style(style).looped.as_ref()
    }

    pub(crate) fn pulse(&self, style: StyleId, event: Event) -> Option<&Shift> {
        self.style(style).pulses[event as usize].as_ref()
    }

    /// How `moved`, one property or the place, moves under `style` in `states`.
    ///
    /// The strongest layer that says wins. In a layer, `transition.offset` beats `transition`.
    pub(crate) fn transition(&self, style: StyleId, states: States, moved: Moved) -> Motion {
        self.moves(style, states, moved).unwrap_or_default()
    }

    /// How a scroll under `style` in `states` goes to where it's sent.
    pub(crate) fn scroll(&self, style: StyleId, states: States) -> Motion {
        self.moves(style, states, Moved::All).unwrap_or(self.slide)
    }

    /// [`transition`](Self::transition), or `None` if no layer says.
    fn moves(&self, style: StyleId, states: States, moved: Moved) -> Option<Motion> {
        let style = self.style(style);
        for layer in self.holding(style, states).rev() {
            let moves = &self.moves[range(&layer.moves)];
            let given = |what| moves.iter().find(|(moves, _)| *moves == what);
            let found = given(moved).or_else(|| match moved {
                Moved::Place => None,
                _ => given(Moved::All),
            });
            if let Some((_, motion)) = found {
                return Some(*motion);
            }
        }
        None
    }

    /// The sound `style` gives for `cue` in `states`, which may be silence: `Some(None)`.
    pub(crate) fn sound(&self, style: StyleId, states: States, cue: Cue) -> Option<Option<NameId>> {
        let style = self.style(style);
        self.holding(style, states).rev().find_map(|layer| {
            let sounds = &self.sounds[range(&layer.sounds)];
            let found = sounds.iter().find(|(given, _)| *given == cue);
            found.map(|(_, name)| *name)
        })
    }
}

/// The host's handles for a sheet's names, found once as a UI takes the sheet up.
#[derive(Debug, Default)]
pub(crate) struct Handles(Vec<Handle>);

#[derive(Clone, Copy, Debug)]
enum Handle {
    /// It didn't load, as the host warned.
    None,
    Font(FontId),
    Image(ImageId, Vec2),
    Sound(SoundId),
}

impl Handles {
    /// Asks `assets` for each of `sheet`'s names, in place of what was here.
    pub(crate) fn find(&mut self, sheet: &Sheet, assets: &mut dyn Assets) {
        self.0.clear();
        self.0.extend(sheet.names.iter().map(|(kind, name)| {
            let found = match kind {
                AssetKind::Font => assets.font(name).map(Handle::Font),
                AssetKind::Image => {
                    (assets.image(name)).map(|(image, size)| Handle::Image(image, size))
                }
                AssetKind::Sound => assets.sound(name).map(Handle::Sound),
            };
            found.unwrap_or(Handle::None)
        }));
    }

    /// The font, or the host's own.
    pub(crate) fn font(&self, name: NameId) -> FontId {
        match self.0.get(name.0 as usize) {
            Some(Handle::Font(font)) => *font,
            _ => FontId::DEFAULT,
        }
    }

    /// The image and its size in pixels.
    pub(crate) fn image(&self, name: NameId) -> Option<(ImageId, Vec2)> {
        match self.0.get(name.0 as usize) {
            Some(Handle::Image(image, size)) => Some((*image, *size)),
            _ => None,
        }
    }

    pub(crate) fn sound(&self, name: NameId) -> Option<SoundId> {
        match self.0.get(name.0 as usize) {
            Some(Handle::Sound(sound)) => Some(*sound),
            _ => None,
        }
    }
}

/// What styles resolve with.
#[derive(Clone, Copy)]
pub(crate) struct Styling<'a> {
    pub(crate) sheet: &'a Sheet,
    pub(crate) handles: &'a Handles,
    pub(crate) ambient: &'a Ambient,
}

impl Styling<'_> {
    /// What a node of `kind` and `style` looks like while `states` hold.
    ///
    /// `own` is what the node reads from data, over everything else
    /// ([`Template::own`](crate::template::Template::own)). Allocates nothing.
    pub(crate) fn resolve(
        &self,
        kind: Kind,
        style: StyleId,
        own: &[Set],
        states: States,
    ) -> (Look, Box_) {
        let Self {
            sheet,
            handles,
            ambient,
        } = *self;
        let style = sheet.style(style);
        let mut look = Look::default();
        let mut boxed = Box_::of(kind);
        let each = |visit: &mut dyn FnMut(&Set)| {
            sheet.plain.iter().for_each(&mut *visit);
            for layer in sheet.holding(style, states) {
                sheet.sets[range(&layer.sets)].iter().for_each(&mut *visit);
            }
            sheet.sets[range(&style.own)].iter().for_each(&mut *visit);
            own.iter().for_each(&mut *visit);
        };
        // The text's size first, because ems read it.
        each(&mut |set| {
            if let (Prop::TextSize, Value::Numbers { n, .. }) = (set.prop, set.value) {
                look.text_size = n[0];
            }
        });
        look.text_size *= ambient.text_scale;
        let em = look.text_size;
        each(&mut |set| value::put(set, em, handles, &mut look, &mut boxed));
        (look, boxed)
    }

    /// How a node of `style` that looks like `look` leaves, once it's gone from the tree.
    pub(crate) fn going(&self, style: StyleId, look: &Look) -> Going {
        let mut to = *look;
        let leave = self.sheet.leave(style);
        if let Some(leave) = leave {
            self.shift(leave, &mut to);
        }
        Going {
            to,
            motion: leave.map_or(Motion::None, |leave| leave.motion),
        }
    }

    /// Puts what `shift` gives in `look`. Its ems are of the look's own text size.
    pub(crate) fn shift(&self, shift: &Shift, look: &mut Look) {
        let sets = &self.sheet.sets[range(&shift.sets)];
        for set in sets {
            if let (Prop::TextSize, Value::Numbers { n, .. }) = (set.prop, set.value) {
                look.text_size = n[0] * self.ambient.text_scale;
            }
        }
        // Nothing that a shift may hold goes in a box.
        let mut boxed = Box_::of(Kind::Row);
        for set in sets {
            value::put(set, look.text_size, self.handles, look, &mut boxed);
        }
    }
}

fn range(range: &Range<u32>) -> Range<usize> {
    range.start as usize..range.end as usize
}

/// Compiles the styles of a file and of those it reaches into one sheet.
pub(crate) struct Builder<'a> {
    linked: &'a Linked<'a>,
    sheet: Sheet,
    pub(crate) names: Names,
    /// Each style compiled, by its file and its place in it.
    made: HashMap<(usize, usize), StyleId>,
    labels: HashMap<StyleId, StyleId>,
    caps: HashMap<(StyleId, usize), StyleId>,
}

/// Where statements of a style stand, which says what they may be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place<'a> {
    /// A style, a part or a state block.
    Layer,
    /// The block of this name that moves properties.
    Shift(BlockKind, &'a str),
}

/// What a body's properties say, as they're read.
#[derive(Default)]
struct Given {
    sets: Vec<Set>,
    moves: Vec<(Moved, Motion)>,
    sounds: Vec<(Cue, Option<NameId>)>,
    motion: Option<Motion>,
    sweep: f32,
    period: Option<f32>,
}

impl<'a> Builder<'a> {
    /// `flags` are the file's, at most [`States::FLAGS`].
    pub(crate) fn new(linked: &'a Linked<'a>, flags: Vec<Arc<str>>) -> Self {
        let mut names = Names::default();
        let mut sheet = Sheet {
            styles: vec![Style::default()],
            flags,
            ..Sheet::default()
        };
        for (prop, token) in PLAIN {
            sheet
                .plain
                .extend(plain(prop, token, linked.tokens, &mut names));
        }
        if let Some(given) = linked.tokens.get(SLIDE) {
            let (flat, source) = unwritten(given);
            sheet.slide = value::motion(SLIDE, &flat, &source).unwrap_or_default();
        }
        Self {
            linked,
            sheet,
            names,
            made: HashMap::new(),
            labels: HashMap::new(),
            caps: HashMap::new(),
        }
    }

    pub(crate) fn finish(mut self) -> Sheet {
        self.sheet.names = self.names.list;
        self.sheet
    }

    /// The state of the file's flag `name`.
    pub(crate) fn flag(&self, name: &str) -> Option<States> {
        let at = self.sheet.flags.iter().position(|flag| **flag == *name);
        at.map(States::flag)
    }

    /// The style that `name` is in file `file`, compiled, if one is in scope there.
    pub(crate) fn find(&mut self, file: usize, name: &str, diags: &mut Diags) -> Option<StyleId> {
        let at = *self.linked.scopes[file].styles.get(name)?;
        Some(self.make(at, diags))
    }

    /// Whether `style`, or one it extends, gives `prop` in some state.
    pub(crate) fn gives(&self, style: StyleId, prop: Prop) -> bool {
        let layers = &self.sheet.layers[range(&self.sheet.style(style).layers)];
        let mut sets = layers
            .iter()
            .flat_map(|layer| &self.sheet.sets[range(&layer.sets)]);
        sets.any(|set| set.prop == prop)
    }

    /// Compiles style `at`, its file and its place there, and those it extends first.
    pub(crate) fn make(&mut self, at: (usize, usize), diags: &mut Diags) -> StyleId {
        if let Some(&made) = self.made.get(&at) {
            return made;
        }
        let linked = self.linked;
        let mut chain = vec![at];
        let mut parent = StyleId::PLAIN;
        let mut last = at;
        while let Some(name) = &linked.files[last.0].styles[last.1].parent {
            let (file, scope) = (&linked.files[last.0].source, &linked.scopes[last.0]);
            let own = &linked.files[last.0].styles[last.1].name.text;
            // `style button: button` extends the one it replaces.
            let found = match own == &name.text {
                true => scope.outer_styles.get(&*name.text),
                false => scope.styles.get(&*name.text),
            };
            let Some(&next) = found else {
                let (code, message) = if own == &name.text {
                    let message = format!("style `{own}` extends itself");
                    (codes::UI_CYCLE, message)
                } else {
                    let near = suggest(&name.text, scope.styles.keys().copied());
                    (
                        codes::UI_NO_STYLE,
                        format!("no style is named `{}`{near}", name.text),
                    )
                };
                diags.add(file, name.span, code, message);
                break;
            };
            if let Some(&made) = self.made.get(&next) {
                parent = made;
                break;
            }
            if chain.contains(&next) {
                let message = format!("style `{own}` leads back to itself through `{}`", name.text);
                diags.add(file, name.span, codes::UI_CYCLE, message);
                break;
            }
            if chain.len() > MOST_PARENTS {
                break;
            }
            chain.push(next);
            last = next;
        }
        for at in chain.into_iter().rev() {
            let file = linked.files[at.0];
            let style = &file.styles[at.1];
            if self.sheet.style(parent).parents == MOST_PARENTS {
                let span = style.parent.as_ref().unwrap_or(&style.name).span;
                let message = format!("a style extends at most {MOST_PARENTS} others in a line");
                diags.add(&file.source, span, codes::UI_TOO_BIG, message);
                parent = StyleId::PLAIN;
            }
            let name = &style.name.text;
            parent = self.body(at.0, name, &style.body, parent, diags);
            self.made.insert(at, parent);
        }
        parent
    }

    /// Compiles `body`, a style's or a part's in file `file`, over style `parent`.
    fn body(
        &mut self,
        file: usize,
        name: &Arc<str>,
        body: &StyleBody,
        parent: StyleId,
        diags: &mut Diags,
    ) -> StyleId {
        let source = &self.linked.files[file].source;
        let mut style = Style {
            name: name.clone(),
            parents: self.sheet.style(parent).parents + 1,
            ..self.sheet.style(parent).clone()
        };
        twice(&body.blocks, source, diags);
        let given = self.given(source, &body.props, Place::Layer, diags);
        let mut layers = vec![self.layer(States::NONE, given)];
        // State and flag blocks in declaration order; reversed below so earlier blocks win ties of
        // equal strength within this body, while stable sorting keeps child blocks over parent ones.
        let mut state_layers = Vec::new();
        for block in &body.blocks {
            if diags.full() {
                break;
            }
            let Block {
                kind, name, body, ..
            } = block;
            match kind {
                BlockKind::State => {
                    let mut combined = States::NONE;
                    let mut ok = true;
                    for word in block.names() {
                        match self.state(file, word, diags) {
                            Some(state) => combined |= state,
                            None => ok = false,
                        }
                    }
                    let given = self.given(source, &body.props, Place::Layer, diags);
                    if ok && combined != States::NONE {
                        state_layers.push(self.layer(combined, given));
                    }
                }
                BlockKind::Part => {
                    let Some(part) = Part::named(&name.text) else {
                        let names = Part::ALL.into_iter().map(Part::name);
                        let names: Vec<_> = names.filter(|name| !name.is_empty()).collect();
                        let message = format!(
                            "no widget has a part `{}`, only {}{}",
                            brief(&name.text),
                            names.join(", "),
                            suggest(&name.text, names.iter().copied())
                        );
                        diags.add(source, name.span, codes::UI_BAD_PROPERTY, message);
                        continue;
                    };
                    let over = style.parts[part as usize];
                    style.parts[part as usize] = self.body(file, &name.text, body, over, diags);
                }
                BlockKind::Enter | BlockKind::Leave | BlockKind::Loop | BlockKind::Pulse => {
                    let place = Place::Shift(*kind, &name.text);
                    let given = self.given(source, &body.props, place, diags);
                    let shift = Some(self.shift(given));
                    match kind {
                        BlockKind::Enter => style.enter = shift,
                        BlockKind::Leave => style.leave = shift,
                        BlockKind::Loop => style.looped = shift,
                        _ => match EVENTS.iter().find(|(event, _)| **event == *name.text) {
                            Some((_, event)) => style.pulses[*event as usize] = shift,
                            None => {
                                let near = suggest(&name.text, EVENTS.map(|(event, _)| event));
                                let message = format!(
                                    "`{}` isn't an event: a pulse answers `press`, `change`, \
                                     `focus` or `deny`{near}",
                                    brief(&name.text)
                                );
                                diags.add(source, name.span, codes::UI_BAD_PROPERTY, message);
                            }
                        },
                    }
                }
            }
        }
        layers.extend(state_layers.into_iter().rev());
        for layer in &layers {
            style.heeds |= layer.needs;
        }
        let start = self.sheet.layers.len() as u32;
        if self.full(style.layers.len() + layers.len()) {
            let message = "this file's styles and those they extend are too many: split the file";
            diags.add(source, Span::default(), codes::UI_TOO_BIG, message);
            return parent;
        }
        self.sheet.layers.extend_from_within(range(&style.layers));
        self.sheet.layers.extend(layers);
        // A state's block is over the properties of what extends it, so a button of another color
        // still shows the focus. The sort is stable: of one state's blocks, the style's own is
        // last.
        self.sheet.layers[start as usize..].sort_by_key(|layer| layer.needs.strength());
        style.layers = start..self.sheet.layers.len() as u32;
        self.push(style)
    }

    /// Whether `more` layers are too many.
    fn full(&self, more: usize) -> bool {
        self.sheet.layers.len() + more > MOST_LAYERS
    }

    fn push(&mut self, style: Style) -> StyleId {
        self.sheet.styles.push(style);
        StyleId(self.sheet.styles.len() as u32 - 1)
    }

    /// The state that a block named `name` is for, or `None` for a flag that no node here has.
    ///
    /// In the file itself, it refuses a name that's nearly a state's or one of the file's flags'.
    /// A library's styles may name flags that only its users' nodes have.
    fn state(&self, file: usize, name: &crate::ast::Word, diags: &mut Diags) -> Option<States> {
        let flags = &self.sheet.flags;
        if let Some(state) = States::named(&name.text) {
            return Some(state);
        }
        if let Some(flag) = flags.iter().position(|flag| *flag == name.text) {
            return Some(States::flag(flag));
        }
        if file == 0 {
            let states = States::NAMED.iter().map(|(name, _)| *name);
            // `on`, `pad` and `keys` are near too many words to be what was meant.
            let states = states.filter(|state| state.len() > 4);
            let blocks = ["enter", "leave", "loop"];
            let names = states.chain(blocks).chain(flags.iter().map(|flag| &**flag));
            if let Some(near) = nearest(&name.text, names) {
                let message = format!(
                    "`{}` is no state, and no node here has a flag of that name; did you mean \
                     `{near}`?",
                    brief(&name.text)
                );
                let source = &self.linked.files[file].source;
                diags.add(source, name.span, codes::UI_BAD_PROPERTY, message);
            }
        }
        None
    }

    fn layer(&mut self, needs: States, given: Given) -> Layer {
        let sheet = &mut self.sheet;
        Layer {
            needs,
            sets: append(&mut sheet.sets, given.sets),
            moves: append(&mut sheet.moves, given.moves),
            sounds: append(&mut sheet.sounds, given.sounds),
        }
    }

    fn shift(&mut self, given: Given) -> Shift {
        let mut props = Props::default();
        for set in &given.sets {
            props.add(set.prop);
        }
        Shift {
            sets: append(&mut self.sheet.sets, given.sets),
            props,
            motion: given.motion.unwrap_or(DEFAULT_MOTION),
            sweep: given.sweep,
            period: given.period.unwrap_or(DEFAULT_PERIOD),
        }
    }

    /// Reads a body's properties. What's wrong with one leaves it out, reported.
    fn given(
        &mut self,
        source: &Text,
        props: &[Assign],
        place: Place<'_>,
        diags: &mut Diags,
    ) -> Given {
        let mut given = Given::default();
        let mut seen = HashMap::new();
        for assign in props {
            if diags.full() {
                break;
            }
            let name = &assign.name;
            if let Some(first) = seen.insert(&*name.text, name.span) {
                written_twice(&name.text, name.span, first, source, diags);
                continue;
            }
            // What couldn't be read, as was reported.
            if assign.value.is_empty() {
                continue;
            }
            let flat = theme::flatten(
                &assign.value,
                source,
                self.linked.tokens,
                diags,
                &mut |part, diags| reads_nothing(part, source, diags),
            );
            let Some(flat) = flat else {
                continue;
            };
            let read = self.property(source, name, &flat, place, &mut given);
            if let Err(Refusal {
                span,
                code,
                message,
            }) = read
            {
                diags.add(source, span, code, message);
            }
        }
        given
    }

    fn property(
        &mut self,
        source: &Text,
        name: &crate::ast::Word,
        flat: &[Flat],
        place: Place<'_>,
        given: &mut Given,
    ) -> Result<(), Refusal> {
        let refuse = |message: String| Refusal {
            span: name.span,
            code: codes::UI_BAD_PROPERTY,
            message,
        };
        let text = &*name.text;
        if let Some(prop) = Prop::named(text) {
            let (value, _) = value::read(prop, flat, source, &mut self.names)?;
            if let Place::Shift(_, block) = place {
                let still = matches!(value, Value::Picture { .. });
                if !prop.animates() || still {
                    let what = if still { "an image" } else { text };
                    return Err(refuse(format!(
                        "`{what}` doesn't move, so `{block}` can't have it: it goes in the style"
                    )));
                }
            }
            given.sets.push(Set { prop, value });
            return Ok(());
        }
        let one = |takes: &str, least, most| {
            let mut parts = Parts::new(text, takes, source, flat);
            let number = parts.number(least, most)?;
            parts.end().map(|_| number)
        };
        match (place, text) {
            (Place::Shift(..), "motion") => {
                given.motion = Some(value::motion(text, flat, source)?);
            }
            (Place::Shift(BlockKind::Pulse, _), "sweep") => {
                given.sweep = one("the seconds a band of light takes to cross", 0.0, 60.0)?;
            }
            (Place::Shift(BlockKind::Loop, _), "period") => {
                given.period = Some(one("the seconds there and back", 0.05, 600.0)?);
            }
            (Place::Layer, _) if text == "transition" || text.starts_with("transition.") => {
                let moved = match text.strip_prefix("transition.") {
                    None => Moved::All,
                    Some("place") => Moved::Place,
                    Some(prop) => match Prop::named(prop) {
                        Some(prop) if prop.animates() => Moved::One(prop),
                        Some(_) => {
                            return Err(refuse(format!(
                                "`{prop}` doesn't move: it changes at once. `transition.place` \
                                 moves a node to where layout puts it"
                            )));
                        }
                        None => {
                            let names = Prop::ALL.iter().filter(|prop| prop.animates());
                            let names = names.map(|prop| prop.name()).chain(["place"]);
                            let near = suggest(prop, names);
                            let prop = brief(prop);
                            return Err(refuse(format!("no property is named `{prop}`{near}")));
                        }
                    },
                };
                let motion = value::motion(text, flat, source)?;
                given.moves.push((moved, motion));
            }
            (Place::Layer, _) if text.starts_with("sound.") => {
                let Some((_, cue)) = CUES.iter().find(|(cue, _)| *cue == text) else {
                    let near = suggest(text, CUES.map(|(cue, _)| cue));
                    return Err(refuse(format!(
                        "`{}` isn't an event with a sound: `sound.focus`, `sound.press`, \
                         `sound.change`, `sound.back` and `sound.deny` are{near}",
                        brief(text)
                    )));
                };
                let takes = "a sound's name, path or ID, or `none`";
                let mut parts = Parts::new(text, takes, source, flat);
                let sound = match parts.eat("none") {
                    true => None,
                    false => Some(self.names.id(AssetKind::Sound, parts.asset()?)),
                };
                given.sounds.push((*cue, sound));
                parts.end()?;
            }
            (_, "motion" | "sweep" | "period") => {
                return Err(refuse(match (text, place) {
                    ("motion", _) => "`motion` goes in `enter`, `leave` or `pulse`. A style has \
                                      `transition`"
                        .to_owned(),
                    ("sweep", _) => "`sweep` goes in a `pulse`".to_owned(),
                    _ => "`period` goes in a `loop`".to_owned(),
                }));
            }
            (Place::Shift(_, block), _)
                if text.starts_with("transition") || text.starts_with("sound.") =>
            {
                return Err(refuse(format!(
                    "`{text}` goes in the style: `{block}` moves by its `motion`"
                )));
            }
            (_, "style") => {
                return Err(refuse(
                    "a style extends another by its name: `style danger: menu.item { … }`"
                        .to_owned(),
                ));
            }
            _ if template::behaves(text) => {
                return Err(refuse(format!(
                    "`{text}` goes on a node, not in a style: a style holds only how a node \
                     looks and moves"
                )));
            }
            (Place::Shift(BlockKind::Loop, _), "duration" | "time" | "speed") => {
                return Err(refuse(format!(
                    "no property is named `{text}`: the seconds that a loop takes, there and back, \
                     are its `period`"
                )));
            }
            (Place::Shift(_, block), "duration" | "time" | "speed" | "easing") => {
                return Err(refuse(format!(
                    "no property is named `{text}`: how `{block}` moves, and for how long, is its \
                     `motion: ease 0.2`"
                )));
            }
            _ if elsewhere::property(text).is_some() => {
                let hint = elsewhere::property(text).unwrap_or_default();
                return Err(refuse(format!(
                    "no property is named `{}`: {hint}",
                    brief(text)
                )));
            }
            _ => {
                let names = Prop::ALL.iter().map(|prop| prop.name());
                let names = names.chain(["transition", "motion", "sweep", "period"]);
                let near = suggest(text, names.chain(CUES.map(|(cue, _)| cue)));
                return Err(refuse(format!(
                    "no property is named `{}`{near}",
                    brief(text)
                )));
            }
        }
        Ok(())
    }

    /// `base` with `sets`, what a node writes itself, over everything in it.
    pub(crate) fn own(&mut self, base: StyleId, sets: Vec<Set>) -> StyleId {
        if sets.is_empty() {
            return base;
        }
        let style = Style {
            own: append(&mut self.sheet.sets, sets),
            base: Some(base),
            ..self.sheet.style(base).clone()
        };
        self.push(style)
    }

    /// Has `style`'s controls' own texts look as `style`'s text does.
    ///
    /// A control's own text is a node of its own, so it takes only the `text` properties: the
    /// control itself draws the fill and has the opacity.
    pub(crate) fn label(&mut self, style: StyleId) -> StyleId {
        if let Some(&label) = self.labels.get(&style) {
            return label;
        }
        let mut label = self.sheet.style(style).clone();
        if let Some(base) = label.base {
            let base = self.label(base);
            label.layers = self.sheet.style(base).layers.clone();
            label.own = self.text_of(&label.own).0;
        } else {
            let start = self.sheet.layers.len() as u32;
            for at in range(&label.layers) {
                let mut layer = self.sheet.layers[at].clone();
                layer.sets = self.text_of(&layer.sets).0;
                layer.sounds = 0..0;
                self.sheet.layers.push(layer);
            }
            label.layers = start..self.sheet.layers.len() as u32;
        }
        let pulses = label.pulses.iter_mut();
        let shifts = [&mut label.enter, &mut label.leave, &mut label.looped];
        for slot in shifts.into_iter().chain(pulses) {
            if let Some(shift) = slot {
                (shift.sets, shift.props) = self.text_of(&shift.sets);
                shift.sweep = 0.0;
                if shift.props.is_empty() {
                    *slot = None;
                }
            }
        }
        label.parts = [StyleId::PLAIN; Part::ALL.len()];
        let label = self.push(label);
        self.labels.insert(style, label);
        self.sheet.styles[style.0 as usize].parts[Part::Label as usize] = label;
        label
    }

    /// Has `part` of `style`'s prompts, their cap, icon or keys, be written as `style`'s text is,
    /// where its block says nothing else. What a prompt writes itself is over both.
    pub(crate) fn cap(&mut self, style: StyleId, part: Part) -> StyleId {
        if let Some(&cap) = self.caps.get(&(style, part as usize)) {
            return cap;
        }
        let label = self.label(style);
        let text = self.sheet.style(label).clone();
        let mut cap = match self.sheet.style(style).base {
            Some(base) => {
                let base = self.cap(base, part);
                self.sheet.style(base).clone()
            }
            None => {
                let own = self.sheet.part(style, part);
                let mut cap = self.sheet.style(own).clone();
                let start = self.sheet.layers.len() as u32;
                for layers in [&text.layers, &cap.layers] {
                    self.sheet.layers.extend_from_within(range(layers));
                }
                cap.layers = start..self.sheet.layers.len() as u32;
                cap.heeds |= text.heeds;
                cap.enter = cap.enter.or(text.enter);
                cap.leave = cap.leave.or(text.leave);
                cap.looped = cap.looped.or(text.looped);
                for (pulse, under) in cap.pulses.iter_mut().zip(text.pulses) {
                    *pulse = pulse.take().or(under);
                }
                cap
            }
        };
        cap.own = text.own;
        let cap = self.push(cap);
        self.caps.insert((style, part as usize), cap);
        self.sheet.styles[style.0 as usize].parts[part as usize] = cap;
        cap
    }

    /// The `text` properties among `sets`, as a range of their own.
    fn text_of(&mut self, sets: &Range<u32>) -> (Range<u32>, Props) {
        let mut props = Props::default();
        let start = self.sheet.sets.len() as u32;
        for at in range(sets) {
            let set = self.sheet.sets[at];
            if set.prop.is_text() {
                props.add(set.prop);
                self.sheet.sets.push(set);
            }
        }
        (start..self.sheet.sets.len() as u32, props)
    }
}

fn append<T>(to: &mut Vec<T>, from: Vec<T>) -> Range<u32> {
    let start = to.len() as u32;
    to.extend(from);
    start..to.len() as u32
}

/// `prop`'s default, from the theme's token `token`.
fn plain(prop: Prop, token: &str, tokens: &Tokens, names: &mut Names) -> Option<Set> {
    let (flat, source) = unwritten(tokens.get(token)?);
    let (value, _) = value::read(prop, &flat, &source, names).ok()?;
    Some(Set { prop, value })
}

/// A token's `parts` as a value is read from, for what no file writes.
fn unwritten(parts: &[Lit]) -> (Vec<Flat>, Text) {
    let flat = parts.iter().map(|lit| Flat {
        span: Span::default(),
        lit: lit.clone(),
    });
    let source = Text {
        path: "".into(),
        text: "".into(),
    };
    (flat.collect(), source)
}

/// The tokens that the default look of text needs and `tokens` lacks, or has in a form it can't be.
pub(crate) fn lacking(tokens: &Tokens) -> impl Iterator<Item = &'static str> {
    let lacks =
        |(prop, token): &(Prop, &str)| plain(*prop, token, tokens, &mut Names::default()).is_none();
    PLAIN.into_iter().filter(lacks).map(|(_, token)| token)
}

/// Refuses `part` of a style, which reads data.
fn reads_nothing(part: &ValuePart, source: &Text, diags: &mut Diags) -> Option<Lit> {
    let name = match part.what {
        What::Bound(..) => format!("`{}`", brief(source.slice(part.span))),
        _ => "a string with braces".to_owned(),
    };
    let message = format!(
        "a style reads no data, and {name} does: write it on the node, or give the node a `flag` \
         and the style a block of its name"
    );
    diags.add(source, part.span, codes::UI_BAD_VALUE, message);
    None
}

pub(crate) fn written_twice(name: &str, span: Span, first: Span, source: &Text, diags: &mut Diags) {
    let (line, _) = first.place(&source.text);
    let message = format!(
        "`{}` is written twice here, first on line {line}: keep one",
        brief(name)
    );
    diags.add(source, span, codes::UI_DUPLICATE_NAME, message);
}

/// Refuses a block written twice in one style, or duplicate state words in one block header.
fn twice(blocks: &[Block], source: &Text, diags: &mut Diags) {
    let mut seen: HashMap<(u8, Vec<&str>), Span> = HashMap::new();
    for block in blocks {
        if diags.full() {
            break;
        }
        let kind = match block.kind {
            BlockKind::Pulse => 1,
            BlockKind::Part => 2,
            _ => 0,
        };
        if block.kind == BlockKind::State {
            let mut words: Vec<&crate::ast::Word> = Vec::new();
            let mut dup_in_header = false;
            for word in block.names() {
                if let Some(first) = words.iter().find(|prev| prev.text == word.text) {
                    written_twice(&word.text, word.span, first.span, source, diags);
                    dup_in_header = true;
                } else {
                    words.push(word);
                }
            }
            if dup_in_header {
                continue;
            }
            let mut key: Vec<&str> = words.iter().map(|word| &*word.text).collect();
            key.sort_unstable();
            let span = block
                .more
                .last()
                .map_or(block.name.span, |last| block.name.span.to(last.span));
            if let Some(first) = seen.insert((kind, key), span) {
                written_twice(source.slice(span), span, first, source, diags);
            }
        } else if let Some(first) = seen.insert((kind, vec![&*block.name.text]), block.name.span) {
            written_twice(&block.name.text, block.name.span, first, source, diags);
        }
    }
}

#[cfg(test)]
mod tests;
