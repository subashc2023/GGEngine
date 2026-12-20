//! What the engine lends gg-ui: texts' sizes from its fonts, assets by name, and what's on the
//! player's keys and buttons.

use std::collections::HashMap;

use gg_core::math::{Vec2, Vec4};
use gg_renderer::{Texture, Viewport};
use gg_ui::{
    Ambient, AssetKind, Control, Device, FileId, FontId, ImageId, Measure, PadLook, Prompt, SoundId,
};

use super::GameUi;
use crate::actions::PlayerBindings;
use crate::assets::Assets;
use crate::canvas::CANVAS_HEIGHT;
use crate::font::Fonts;
use crate::font::icons::Icon;
use crate::{
    Align, BoundSlot, Font, Input, InputDevice, Key, PadButton, PadKind, SlotWay, Sound, Source,
    Stick, TextEffects, TextStyle,
};

/// The name of the engine's bold font among the assets.
pub(crate) const BOLD: &str = "gg-engine/Inter Bold";

/// An engine-embedded image exposed to UIs as `gg:<name>`.
#[derive(Clone, Copy)]
pub(crate) struct OwnImage {
    pub(crate) name: &'static str,
    pub(crate) png: &'static [u8],
    /// Optional maximum width in pixels; larger images are halved to fit on load.
    pub(crate) max_width: Option<u32>,
}

/// The engine's own images that a file names `gg:NAME`, each with its PNG and optional max width.
pub(crate) const IMAGES: [OwnImage; 2] = [
    OwnImage {
        name: "mark",
        png: include_bytes!("../../assets/front_end/mark.png"),
        max_width: None,
    },
    OwnImage {
        name: "mark_small",
        png: include_bytes!("../../assets/front_end/mark.png"),
        max_width: Some(512),
    },
];

/// What a UI takes input, steps and draws by, which the context lends beside its UIs.
pub(crate) struct Lent<'a> {
    pub(crate) fonts: &'a mut Fonts,
    pub(crate) assets: &'a Assets,
    pub(crate) bindings: &'a PlayerBindings,
    pub(crate) input: &'a Input,
    /// The game's view as the last frame handed it off, while it had an area.
    pub(crate) view: Option<Viewport>,
    pub(crate) ambient: Ambient,
}

/// The device last used, as gg-ui has it.
pub(crate) fn device(device: InputDevice) -> Device {
    match device {
        InputDevice::KeyboardMouse => Device::Keys,
        InputDevice::Pad(PadKind::Xbox) => Device::Pad(PadLook::Xbox),
        InputDevice::Pad(PadKind::PlayStation) => Device::Pad(PadLook::PlayStation),
        InputDevice::Pad(PadKind::Nintendo) => Device::Pad(PadLook::Nintendo),
        InputDevice::Pad(PadKind::Other) => Device::Pad(PadLook::Other),
    }
}

/// `view`'s size in canvas units, 1,080 down, and its pixels in a unit.
///
/// Before the first frame is handed off, it's 1,920 units across, a pixel each.
pub(crate) fn units(view: Option<Viewport>) -> (Vec2, f32) {
    view.map_or((Vec2::new(1920.0, CANVAS_HEIGHT), 1.0), |view| {
        let [width, height] = view.size.map(|side| side as f32);
        let size = Vec2::new(width / height * CANVAS_HEIGHT, CANVAS_HEIGHT);
        (size, height / CANVAS_HEIGHT)
    })
}

/// The font that gg-ui has as `font`. `None` is the engine's own.
pub(super) fn font(font: FontId) -> Option<Font> {
    (font.0 as usize).checked_sub(1).map(Font::new)
}

fn font_id(font: Font) -> FontId {
    FontId(font.index() as u32 + 1)
}

/// The texture that gg-ui has as `image`, if it's still there. `names` has the engine's own.
pub(super) fn texture(assets: &Assets, names: &Names, image: ImageId) -> Option<Texture> {
    let mut own = names.images.iter().map(|&(_, texture)| texture);
    let own = || own.find(|texture| texture.index() == image.0);
    assets.texture_at(image.0).or_else(own)
}

/// Texts' sizes, from the fonts.
pub(super) struct Texts<'a> {
    pub(super) fonts: &'a mut Fonts,
    /// Where a text is wrapped, kept for its room.
    pub(super) wrapped: &'a mut String,
}

fn style(id: FontId, size: f32) -> TextStyle {
    TextStyle {
        font: font(id),
        size,
        color: Vec4::ONE,
        align: [Align::Start; 2],
    }
}

/// Copies `text` into `into`, replacing each `\n` at a byte offset in `soft_breaks` with U+2028
/// (Line Separator, `Bidi_Class = WS`), and returns `shown` adjusted by +2 per replaced break
/// before `shown`.
pub(super) fn mark_soft_breaks(
    text: &str,
    soft_breaks: &[u32],
    shown: usize,
    into: &mut String,
) -> usize {
    into.clear();
    let mut cursor = 0usize;
    let mut adjusted = shown;
    for &offset in soft_breaks {
        let offset = offset as usize;
        if offset < cursor || offset >= text.len() || text.as_bytes()[offset] != b'\n' {
            continue;
        }
        into.push_str(&text[cursor..offset]);
        into.push('\u{2028}');
        if offset < shown {
            adjusted += 2;
        }
        cursor = offset + 1;
    }
    into.push_str(&text[cursor..]);
    adjusted
}

impl Measure for Texts<'_> {
    fn measure(&mut self, text: &str, font: FontId, size: f32, tracking: f32, line: f32) -> Vec2 {
        let effects = TextEffects {
            tracking,
            line,
            ..TextEffects::default()
        };
        self.fonts.measure_with(text, &style(font, size), &effects)
    }

    fn measure_wrapped(
        &mut self,
        text: &str,
        soft_breaks: &[u32],
        font: FontId,
        size: f32,
        tracking: f32,
        line: f32,
    ) -> Vec2 {
        let effects = TextEffects {
            tracking,
            line,
            ..TextEffects::default()
        };
        let style = style(font, size);
        if soft_breaks.is_empty() {
            return self.fonts.measure_with(text, &style, &effects);
        }
        mark_soft_breaks(text, soft_breaks, text.len(), self.wrapped);
        self.fonts.measure_with(self.wrapped, &style, &effects)
    }

    fn wrap(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        tracking: f32,
        width: f32,
        into: &mut String,
    ) {
        (self.fonts).wrap(text, &style(font, size), tracking, width, self.wrapped);
        into.push_str(self.wrapped);
    }

    fn caret(&mut self, text: &str, font: FontId, size: f32, tracking: f32, at: usize) -> f32 {
        self.fonts.caret(text, &style(font, size), tracking, at)
    }

    fn byte_at(&mut self, text: &str, font: FontId, size: f32, tracking: f32, x: f32) -> usize {
        self.fonts.byte_at(text, &style(font, size), tracking, x)
    }

    fn selection(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        tracking: f32,
        range: std::ops::Range<usize>,
        into: &mut Vec<(f32, f32)>,
    ) {
        self.fonts
            .selection(text, &style(font, size), tracking, range, into);
    }

    fn right_to_left(&mut self, text: &str) -> bool {
        crate::font::right_to_left(text)
    }
}

/// What the UIs' files and data name, as far as the assets themselves don't say.
#[derive(Debug, Default)]
pub(crate) struct Names {
    /// The sizes in pixels of the textures that UIs showed, by the textures' indices. Zero for one
    /// whose size nothing says.
    sizes: HashMap<u32, Vec2>,
    /// The engine's own images that were loaded, by their names in [`IMAGES`]. No scene or script
    /// can name one, so they aren't among the assets.
    images: Vec<(&'static str, Texture)>,
    /// The sounds, by their [`SoundId`]s. One is loaded as it's first to be heard.
    sounds: Vec<NamedSound>,
    sound_ids: HashMap<Box<str>, SoundId>,
    /// What a UI asked for that isn't loaded. The context loads it, and the UIs ask again.
    wanted: Vec<(AssetKind, Box<str>)>,
    /// What didn't load, as was warned, so no frame tries it again.
    failed: Vec<(AssetKind, Box<str>)>,
    /// Loaded UI files' gg-ui [`FileId`]s, indexed by the file index returned from `Uis::add_file`.
    pub(super) file_ids: Vec<FileId>,
    /// Each added [`GameUi`]'s file index into [`file_ids`](Self::file_ids), indexed by `ui.0`.
    pub(super) ui_files: Vec<usize>,
}

/// A sound that a style or a theme names.
#[derive(Debug)]
struct NamedSound {
    name: Box<str>,
    heard: Heard,
}

/// What there is of a sound.
#[derive(Clone, Copy, Debug)]
enum Heard {
    NotYet,
    /// It didn't load, as was warned.
    Never,
    As(Sound),
}

impl Names {
    /// Has the context load `name`, unless it failed before.
    fn want(&mut self, kind: AssetKind, name: &str) {
        let same = |known: &(AssetKind, Box<str>)| known.0 == kind && *known.1 == *name;
        if !self.failed.iter().chain(&self.wanted).any(same) {
            self.wanted.push((kind, name.into()));
        }
    }

    /// The sound that gg-ui has as `id`, or the name to load it by the first time.
    pub(crate) fn sound(&self, id: SoundId) -> Option<std::result::Result<Sound, &str>> {
        let named = self.sounds.get(id.0 as usize)?;
        match named.heard {
            Heard::NotYet => Some(Err(&named.name)),
            Heard::Never => None,
            Heard::As(sound) => Some(Ok(sound)),
        }
    }

    /// Notes what came of loading the sound that gg-ui has as `id`.
    pub(crate) fn loaded(&mut self, id: SoundId, sound: Option<Sound>) {
        if let Some(named) = self.sounds.get_mut(id.0 as usize) {
            named.heard = sound.map_or(Heard::Never, Heard::As);
        }
    }

    /// What's to be loaded, taking it.
    pub(crate) fn take_wanted(&mut self) -> Vec<(AssetKind, Box<str>)> {
        std::mem::take(&mut self.wanted)
    }

    /// Notes that `name` didn't load. False if that's known.
    pub(crate) fn fail(&mut self, kind: AssetKind, name: &str) -> bool {
        let known = (self.failed.iter()).any(|known| known.0 == kind && *known.1 == *name);
        if !known {
            self.failed.push((kind, name.into()));
        }
        !known
    }

    /// Has what failed tried again, as after files changed. False if nothing had failed.
    #[cfg(feature = "dev")]
    pub(super) fn retry(&mut self) -> bool {
        for named in &mut self.sounds {
            if let Heard::Never = named.heard {
                named.heard = Heard::NotYet;
            }
        }
        !std::mem::take(&mut self.failed).is_empty()
    }

    /// Notes `texture`'s size in pixels.
    pub(crate) fn sized(&mut self, texture: Texture, size: Vec2) {
        self.sizes.insert(texture.index(), size);
    }

    /// Notes that `texture`, of `size` pixels, is the engine's own image `name`.
    pub(crate) fn own(&mut self, name: &'static str, texture: Texture, size: Vec2) {
        self.images.push((name, texture));
        self.sized(texture, size);
    }

    /// The engine's own image `name`, once it's loaded.
    pub(crate) fn own_image(&self, name: &str) -> Option<Texture> {
        let own = self.images.iter().find(|(own, _)| *own == name);
        own.map(|&(_, texture)| texture)
    }

    /// Removes the engine's own image `name` and its cached size, returning its texture if loaded.
    pub(crate) fn remove_own(&mut self, name: &str) -> Option<Texture> {
        let pos = self.images.iter().position(|(own, _)| *own == name)?;
        let (_, texture) = self.images.swap_remove(pos);
        self.sizes.remove(&texture.index());
        Some(texture)
    }

    /// Records the [`FileId`] for the file at `index` in `Uis`.
    pub(crate) fn record_file(&mut self, index: usize, id: FileId) {
        if self.file_ids.len() == index {
            self.file_ids.push(id);
        } else if index < self.file_ids.len() {
            self.file_ids[index] = id;
        }
    }

    /// Records the file index backing `ui`.
    pub(crate) fn record_ui(&mut self, ui: GameUi, file: usize) {
        let ui_index = ui.0 as usize;
        if self.ui_files.len() == ui_index {
            self.ui_files.push(file);
        } else if ui_index < self.ui_files.len() {
            self.ui_files[ui_index] = file;
        }
    }

    /// Cached pixel dimensions of the engine's own image `name`, if currently loaded.
    #[cfg(test)]
    pub(crate) fn own_image_size(&self, name: &str) -> Option<Vec2> {
        let texture = self.own_image(name)?;
        self.sizes.get(&texture.index()).copied()
    }

    /// Notes `texture`'s new size, if a UI showed it. Returns whether one did.
    #[cfg(feature = "dev")]
    pub(super) fn resized(&mut self, texture: Texture, size: Vec2) -> bool {
        let known = self.sizes.get_mut(&texture.index());
        known.is_some_and(|known| std::mem::replace(known, size) != size)
    }
}

/// Assets by the names UIs give them, and what's on the player's keys.
pub(super) struct Found<'a> {
    pub(super) assets: &'a Assets,
    pub(super) names: &'a mut Names,
    pub(super) bindings: &'a PlayerBindings,
}

impl gg_ui::Assets for Found<'_> {
    fn font(&mut self, name: &str) -> Option<FontId> {
        let found = match name {
            "inter" => return Some(FontId::DEFAULT),
            "inter-bold" => self.assets.font(BOLD),
            name => self.assets.font(name),
        };
        if found.is_none() {
            self.names.want(AssetKind::Font, name);
        }
        found.map(font_id)
    }

    fn image(&mut self, name: &str) -> Option<(ImageId, Vec2)> {
        let texture = match name.strip_prefix("gg:") {
            Some(own) => self.names.own_image(own),
            None => self.assets.live_texture(name),
        };
        let found = texture.and_then(|texture| {
            let size = self.names.sizes.get(&texture.index())?;
            Some((ImageId(texture.index()), *size))
        });
        if found.is_none() {
            self.names.want(AssetKind::Image, name);
        }
        found
    }

    fn sound(&mut self, name: &str) -> Option<SoundId> {
        if let Some(&known) = self.names.sound_ids.get(name) {
            return Some(known);
        }
        let id = SoundId(self.names.sounds.len() as u32);
        self.names.sounds.push(NamedSound {
            name: name.into(),
            heard: Heard::NotYet,
        });
        self.names.sound_ids.insert(name.into(), id);
        Some(id)
    }

    fn prompt(&mut self, prompt: Prompt<'_>, device: Device, into: &mut String) -> bool {
        let pads = match device {
            Device::Keys => None,
            Device::Pad(PadLook::Xbox) => Some(PadKind::Xbox),
            Device::Pad(PadLook::PlayStation) => Some(PadKind::PlayStation),
            Device::Pad(PadLook::Nintendo) => Some(PadKind::Nintendo),
            Device::Pad(PadLook::Other) => Some(PadKind::Other),
        };
        match prompt {
            Prompt::Control(control) => write_control(control, pads, into),
            Prompt::Move { wasd } => write_move(wasd, pads, into),
            Prompt::Action(name) => {
                let mut bound = self.bindings.bound().iter();
                let action = bound.find(|bound| bound.name == name);
                action.is_some_and(|action| write_action(&action.slots, pads, into))
            }
        }
    }
}

/// Writes what's on the key for `control`, or on the button of a pad of kind `pads`. Returns
/// whether it wrote a picture ([`Source::icon`]).
///
/// [`events`](super::events) reads the same ones.
fn write_control(control: Control, pads: Option<PadKind>, into: &mut String) -> bool {
    let [key, button] = match control {
        Control::Confirm => [Source::Key(Key::Enter), Source::PadButton(PadButton::South)],
        Control::Back => [Source::Key(Key::Escape), Source::PadButton(PadButton::East)],
        Control::Next => [
            Source::Key(Key::KeyE),
            Source::PadButton(PadButton::RightShoulder),
        ],
        Control::Previous => [
            Source::Key(Key::KeyQ),
            Source::PadButton(PadButton::LeftShoulder),
        ],
        Control::Alt => [Source::Key(Key::KeyR), Source::PadButton(PadButton::North)],
    };
    let source = if pads.is_some() { button } else { key };
    write_sources(std::iter::once(source), pads, into)
}

/// Writes what's on the keys or D-pad for focus navigation. Returns whether it wrote a picture.
fn write_move(wasd: bool, pads: Option<PadKind>, into: &mut String) -> bool {
    match pads {
        None => {
            into.push_str(if wasd { WASD_OR_ARROWS } else { ARROWS });
            false
        }
        Some(_) => draw(Icon::DPad([true; 4]), into),
    }
}

/// Draws `icon`, one of the engine's. Returns that it did.
fn draw(icon: Icon, into: &mut String) -> bool {
    into.extend(icon.character());
    true
}

/// Writes `sources` after each other: as pictures if each has one, and else by their labels.
/// Returns whether it wrote pictures.
fn write_sources(
    sources: impl Iterator<Item = Source> + Clone,
    pads: Option<PadKind>,
    into: &mut String,
) -> bool {
    let pads = pads.unwrap_or_default();
    let icons = sources.clone().map(|source| source.icon(pads));
    if icons.clone().all(|icon| icon.is_some()) {
        into.extend(icons.flatten());
        return true;
    }
    for (nth, source) in sources.enumerate() {
        if nth > 0 {
            into.push(' ');
        }
        into.push_str(&source.label(pads));
    }
    false
}

const ARROWS: &str = "Arrows";
const WASD_OR_ARROWS: &str = "WASD / Arrows";

/// Writes the first of `slots`' bindings that's on a pad of kind `pads`, or on the keyboard and
/// mouse. Returns whether it wrote pictures.
///
/// A button's is its one source. An axis's is each of its ways, `W A S D`, or what they are
/// together: the arrows, a D-pad or a stick.
fn write_action(slots: &[BoundSlot], pads: Option<PadKind>, into: &mut String) -> bool {
    let here = |slot: &BoundSlot| slot.pad == pads.is_some() && slot.source.is_some();
    let Some(first) = slots.iter().position(here) else {
        return false;
    };
    // As they're written: up, left, down and right, like the keys are on a keyboard.
    const ORDER: [SlotWay; 7] = [
        SlotWay::Press,
        SlotWay::Up,
        SlotWay::Left,
        SlotWay::Down,
        SlotWay::Right,
        SlotWay::Negative,
        SlotWay::Positive,
    ];
    let mut ways = [None; ORDER.len()];
    for slot in slots[first..].iter().take_while(|slot| here(slot)) {
        let place = ORDER.iter().position(|&way| way == slot.way);
        let way = &mut ways[place.expect("every way is in the order")];
        // The same way again is the next binding's.
        if way.is_some() {
            break;
        }
        *way = slot.source;
    }
    let sources = || ways.iter().copied().flatten();
    let all = |is: fn(Source) -> bool| sources().count() > 1 && sources().all(is);
    if all(|source| matches!(source, Source::PadStick(Stick::Left, _))) {
        return draw(Icon::stick(Stick::Left, None), into);
    }
    if all(|source| matches!(source, Source::PadStick(Stick::Right, _))) {
        return draw(Icon::stick(Stick::Right, None), into);
    }
    if all(on_d_pad) {
        use PadButton::{DPadDown, DPadLeft, DPadRight, DPadUp};
        let ways = [DPadRight, DPadUp, DPadLeft, DPadDown];
        let bound = ways.map(|way| sources().any(|source| source == Source::PadButton(way)));
        let icon = Icon::DPad(bound);
        if icon.character().is_some() {
            return draw(icon, into);
        }
    }
    if sources().count() == 4 && all(is_arrow) {
        into.push_str(ARROWS);
        return false;
    }
    write_sources(sources(), pads, into)
}

fn on_d_pad(source: Source) -> bool {
    use PadButton::{DPadDown, DPadLeft, DPadRight, DPadUp};
    matches!(
        source,
        Source::PadButton(DPadLeft | DPadRight | DPadUp | DPadDown)
    )
}

fn is_arrow(source: Source) -> bool {
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    matches!(
        source,
        Source::Key(ArrowLeft | ArrowRight | ArrowUp | ArrowDown)
    )
}
