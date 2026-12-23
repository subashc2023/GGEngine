//! What the tests of whole frames share: a host that draws nothing, and a UI run on it frame by
//! frame, as an engine does.

use std::path::Path;

use gg_core::math::Vec2;
use gg_ui::{
    Ambient, Assets, Device, Diagnostic, FontId, Frame, ImageId, Input, Legend, Library, Measure,
    Paint, Prompt, Rect, SoundId, Source, UiEvent, UiInstance,
};

/// Seconds between frames.
pub const DT: f32 = 1.0 / 60.0;

/// The showcase's theme, which changes every token a theme is for.
pub const BRUTAL: (&str, &str) = ("ui/brutal.theme", include_str!("../files/poster.theme"));

/// Text whose letters are all half an em wide and 1.2 ems tall.
#[derive(Debug, Default)]
pub struct Letters;

impl Measure for Letters {
    fn measure(&mut self, text: &str, _font: FontId, size: f32, tracking: f32, line: f32) -> Vec2 {
        let widest = text.split('\n').map(|line| line.chars().count()).max();
        let lines = text.split('\n').count() as f32;
        let line = if line == 0.0 { 1.2 } else { line };
        let wide = widest.unwrap_or_default() as f32 * (0.5 + tracking);
        Vec2::new(wide, 1.2 + (lines - 1.0) * line) * size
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
}

/// Handles that are the order names came in.
#[derive(Debug, Default)]
pub struct Names {
    pub fonts: Vec<String>,
    pub images: Vec<String>,
    pub sounds: Vec<String>,
}

fn place(names: &mut Vec<String>, name: &str) -> u32 {
    let found = names.iter().position(|known| known == name);
    found.unwrap_or_else(|| {
        names.push(name.to_owned());
        names.len() - 1
    }) as u32
}

impl Assets for Names {
    fn font(&mut self, name: &str) -> Option<FontId> {
        Some(FontId(place(&mut self.fonts, name) + 1))
    }

    fn image(&mut self, name: &str) -> Option<(ImageId, Vec2)> {
        Some((ImageId(place(&mut self.images, name)), Vec2::splat(64.0)))
    }

    fn sound(&mut self, name: &str) -> Option<SoundId> {
        Some(SoundId(place(&mut self.sounds, name)))
    }

    fn prompt(&mut self, prompt: Prompt<'_>, device: Device, into: &mut String) -> Legend {
        let keys = match (prompt, device) {
            (Prompt::Move { wasd: true }, Device::Keys) => "W\n↑\tA\n←\tS\n↓\tD\n→",
            (Prompt::Move { wasd: false }, Device::Keys) => "↑\t←\t↓\t→",
            (Prompt::Action("Turn"), Device::Keys) => "\tQ\t\tE",
            _ => "",
        };
        if !keys.is_empty() {
            into.push_str(keys);
            return Legend::Keys;
        }
        into.push_str(match (prompt, device) {
            (Prompt::Action(action), _) => action,
            (Prompt::Move { .. }, _) => "D-Pad",
            (_, Device::Keys) => "Enter",
            (_, Device::Pad(_)) => "A",
        });
        Legend::Words
    }
}

/// Reads what a file uses from the crate's fixtures.
pub struct Files;

impl Source for Files {
    fn read(&mut self, path: &str) -> Result<String, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/files");
        std::fs::read_to_string(root.join(path)).map_err(|error| error.to_string())
    }
}

pub fn said(found: &[Diagnostic]) -> String {
    let found: Vec<String> = found.iter().map(ToString::to_string).collect();
    found.join("\n")
}

/// A UI, the library it's from, and what its last frame painted.
pub struct Stage {
    pub library: Library,
    pub ui: UiInstance,
    pub names: Names,
    pub ambient: Ambient,
    pub view: Vec2,
    pub pixel: f32,
    pub paint: Paint,
    pub frames: u32,
}

impl Stage {
    /// The UI that `text` is in `theme`, with no frame run.
    pub fn new(theme: Option<(&str, &str)>, text: &str) -> Self {
        let mut library = Library::new();
        let set = library.set_theme(theme);
        set.unwrap_or_else(|found| panic!("{}", said(&found)));
        let file = library.load("test.ui", text, &mut Files);
        let file = file.unwrap_or_else(|found| panic!("{}\n{text}", said(&found)));
        Self {
            ui: UiInstance::new(&library, file, "test"),
            library,
            names: Names::default(),
            ambient: Ambient::default(),
            view: Vec2::new(1920.0, 1080.0),
            pixel: 1.0,
            paint: Paint::default(),
            frames: 0,
        }
    }

    /// Lends `run` a frame, with the UI and what it paints.
    fn lend<R>(&mut self, run: impl FnOnce(&mut UiInstance, &mut Paint, &mut Frame<'_>) -> R) -> R {
        let mut frame = Frame {
            library: &self.library,
            measure: &mut Letters,
            assets: &mut self.names,
            ambient: self.ambient,
            view: self.view,
            pixel: self.pixel,
        };
        run(&mut self.ui, &mut self.paint, &mut frame)
    }

    pub fn send(&mut self, input: Input<'_>) -> Option<UiEvent> {
        self.lend(|ui, _, frame| ui.input(frame, input))
    }

    /// A frame: a held way repeats, and everything is updated and painted. It gives the repeat's
    /// event.
    pub fn frame(&mut self) -> Option<UiEvent> {
        self.frames += 1;
        self.lend(|ui, paint, frame| {
            let way = ui.repeat(DT);
            let event = way.and_then(|way| ui.input(frame, Input::Move { way, repeat: true }));
            ui.update(frame, DT);
            paint.clear();
            ui.paint(paint);
            event
        })
    }

    pub fn run(&mut self, frames: u32) {
        for _ in 0..frames {
            self.frame();
        }
    }

    pub fn point(&mut self, at: Vec2) -> Option<UiEvent> {
        self.send(Input::Pointer(Some(at)))
    }

    #[track_caller]
    pub fn rect(&self, name: &str) -> Rect {
        let rect = self.ui.rect(name);
        rect.unwrap_or_else(|| panic!("`{name}` shows"))
    }

    #[track_caller]
    pub fn assert_no_warnings(&mut self) {
        let warned: Vec<Diagnostic> = self.ui.warnings().collect();
        assert!(warned.is_empty(), "{}", said(&warned));
    }
}
