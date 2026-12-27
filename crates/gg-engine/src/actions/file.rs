//! Actions a data file binds, such as the `actions.ron` of a game `gg new` made.
//!
//! The file holds what `gg actions` lists, as RON: each action's name, kind, what it does and its
//! bindings' sources, in the tool API's names. A development build binds it again as it's saved, so
//! a new key needs no Rust. The file's format is [`ActionFile`]'s doc.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::Path;
#[cfg(feature = "dev")]
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
#[cfg(feature = "dev")]
use std::time::{Duration, Instant, SystemTime};

use gg_core::{Error, Result};
use ron::extensions::Extensions;
use serde::{Deserialize, Serialize};
#[cfg(feature = "dev")]
use tracing::info;

use super::{Actions, Binding, Change, Direction, Source};
use crate::{Context, Key, MouseButton, PadButton, Stick, Trigger};

/// The most bytes an actions file may hold.
const MOST: u64 = 1 << 20;

/// The least time between looks at the file, the same as scripts'.
#[cfg(feature = "dev")]
const LOOK: Duration = Duration::from_millis(200);

/// An action a data file names. `Debug` writes the name bare, as scripts and `gg actions` name it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActionName(&'static str);

impl ActionName {
    /// The action named `name`.
    ///
    /// The run keeps each name it's given till it ends, so the name can be `Copy`. A file names
    /// few, and binding it again names the same ones.
    pub fn new(name: &str) -> Self {
        Self(kept(name))
    }

    /// The action's name, as the file gives it.
    pub fn name(self) -> &'static str {
        self.0
    }
}

/// `text` for the rest of the process, one copy however often it's asked for.
pub(super) fn kept(text: &str) -> &'static str {
    static TEXTS: LazyLock<Mutex<HashSet<&'static str>>> = LazyLock::new(Mutex::default);
    let mut texts = TEXTS.lock().expect("no thread panics holding it");
    if let Some(&kept) = texts.get(text) {
        return kept;
    }
    let kept: &'static str = Box::leak(text.into());
    texts.insert(kept);
    kept
}

impl fmt::Debug for ActionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl PartialEq<str> for ActionName {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ActionName {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// Actions bound by a data file, from [`Context::load_actions`].
///
/// It derefs to its [`Actions`], which a layer feeds and lists as it would its own. Call
/// [`look`](Self::look) once a frame, so a development build binds the file again as it's saved.
/// Bindings made in code go at that point, and controls described apart stay.
///
/// The file is a RON list of actions, each with its name, kind, bindings and, optionally, what it
/// does. A binding lists its sources: a button's one, an axis's negative then positive, and a pair
/// of axes' left, right, down and up. Sources and kinds go by the tool API's names, so `gg actions`
/// lists the file as it reads.
///
/// ```ron
/// [
///     (
///         name: "Jump",
///         kind: button,
///         does: "Jumps: `Jumper.height` units high",
///         bindings: [[key("Space")], [pad_button(south)]],
///     ),
///     (
///         name: "Walk",
///         kind: axis,
///         bindings: [[key("KeyA"), key("KeyD")], [pad_stick(left, left), pad_stick(left, right)]],
///     ),
/// ]
/// ```
///
/// A source is a key by its position's name, `key("KeyW")`; a mouse button, `button(left)`, or
/// `button(other(9))`; a pad's button, `pad_button(south)`; a stick's way, `pad_stick(left, up)`;
/// or a trigger's travel, `pad_trigger(right)`.
///
/// A point's one binding is the pointer ([`Binding::Pointer`]):
///
/// ```ron
/// [(name: "Point", kind: point, bindings: [[pointer]])]
/// ```
///
/// Its default binds none and watches no file.
#[derive(Debug, Default)]
pub struct ActionFile {
    actions: Actions<ActionName>,
    /// `None` for a file read from a package, which isn't saved as the game runs.
    #[cfg(feature = "dev")]
    watch: Option<Watch>,
}

#[cfg(feature = "dev")]
#[derive(Debug)]
struct Watch {
    path: PathBuf,
    /// The file's modified time and length as last read. `None` while there's no file.
    stamp: Option<(SystemTime, u64)>,
    looked: Option<Instant>,
    /// The failing stamp that already warned, so transient I/O retries warn once per stamp.
    warned_stamp: Option<(SystemTime, u64)>,
}

impl Deref for ActionFile {
    type Target = Actions<ActionName>;

    fn deref(&self) -> &Self::Target {
        &self.actions
    }
}

impl DerefMut for ActionFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.actions
    }
}

impl ActionFile {
    /// Binds the file's actions again if it was saved since the last look.
    ///
    /// It looks at most every 200 ms. First what was held lets go, like losing focus: `changed`
    /// gets each action's return to rest, which scripts read too ([`Actions::event_shared`]). A
    /// file that doesn't read as actions warns `actions.bad_file`, and the actions stay as they
    /// were. A file deleted binds none.
    ///
    /// It does nothing in a build without `dev`, or for a file read from a package.
    pub fn look(&mut self, cx: &mut Context, changed: impl FnMut(Change<ActionName>)) {
        #[cfg(feature = "dev")]
        self.look_dev(cx, changed);
        #[cfg(not(feature = "dev"))]
        let _ = (cx, changed);
    }

    #[cfg(feature = "dev")]
    fn look_dev(&mut self, cx: &mut Context, changed: impl FnMut(Change<ActionName>)) {
        let Some(watch) = &mut self.watch else {
            return;
        };
        let now = Instant::now();
        if watch.looked.is_some_and(|looked| now - looked < LOOK) {
            return;
        }
        watch.looked = Some(now);
        let stamp = stamp(&watch.path);
        if stamp == watch.stamp {
            return;
        }
        let mut actions = match stamp {
            None => {
                watch.stamp = None;
                watch.warned_stamp = None;
                Actions::default()
            }
            Some(current) => match read_bounded(&cx.project.files, &watch.path) {
                Ok(Some(actions)) => {
                    watch.stamp = Some(current);
                    watch.warned_stamp = None;
                    actions
                }
                Ok(None) => {
                    // Transient delete+recreate race: wait for the next poll to confirm deletion.
                    return;
                }
                Err((error, transient_io)) => {
                    if !transient_io {
                        watch.stamp = Some(current);
                    }
                    if watch.warned_stamp != Some(current) {
                        watch.warned_stamp = Some(current);
                        gg_core::log_warn!(
                            &error,
                            path = %watch.path.display(),
                            "{error:#}; the actions stay as they were"
                        );
                    }
                    return;
                }
            },
        };
        self.actions
            .event_shared(cx, &crate::Event::Focused(false), changed);
        actions.others = std::mem::take(&mut self.actions.others);
        self.actions = actions;
        // A point bound again hears where the pointer is at the next frame.
        cx.player.pointed = None;
        info!(
            code = gg_api::events::ACTIONS_BOUND,
            path = %watch.path.display(),
            actions = self.actions.actions.len(),
            "Bound the actions again, from their saved file"
        );
    }
}

impl Context {
    /// Binds the actions in the file at `path`, such as a game's `actions.ron`.
    ///
    /// The file's format is [`ActionFile`]'s doc. A file not there binds none, and a development
    /// build binds it once it's saved ([`ActionFile::look`]). A run from a package reads the file
    /// from the package.
    ///
    /// # Errors
    ///
    /// - `actions.bad_file` if the file can't be read or isn't a list of actions; if a kind's
    ///   binding has another number of sources, or a key no name; if an action is listed twice or
    ///   has no binding; or if [`Actions::bind`] refuses a binding.
    pub fn load_actions(&mut self, path: impl AsRef<Path>) -> Result<ActionFile> {
        let path = self.resolve_path(path.as_ref());
        let path = path.as_path();
        #[cfg(feature = "dev")]
        let stamp = stamp(path);
        let actions = read_bounded(&self.project.files, path)
            .map_err(|(error, _)| error)?
            .unwrap_or_default();
        Ok(ActionFile {
            actions,
            #[cfg(feature = "dev")]
            watch: self.project.files.packaged().is_none().then(|| Watch {
                path: path.to_owned(),
                stamp,
                looked: None,
                warned_stamp: None,
            }),
        })
    }
}

/// Reads and parses the actions file at `path` within [`MOST`]. `Ok(None)` if the file isn't there.
///
/// The error flag is `true` for I/O read failures (which may clear without changing mtime/length)
/// and `false` for deterministic size, UTF-8, or parse failures.
fn read_bounded(
    files: &crate::package::Files,
    path: &Path,
) -> std::result::Result<Option<Actions<ActionName>>, (Error, bool)> {
    let bad = |why: String| {
        let message = format!("can't read the actions at {}: {why}", path.display());
        Error::new(gg_core::codes::ACTIONS_BAD_FILE, message)
    };
    match files.read(path, MOST + 1) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err((bad(error.to_string()), true)),
        Ok(bytes) if bytes.len() as u64 > MOST => Err((bad("it's over 1 MiB".into()), false)),
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|error| (bad(error.to_string()), false))?;
            parse(path, &text).map(Some).map_err(|error| (error, false))
        }
    }
}

#[cfg(feature = "dev")]
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// The actions the file at `path` binds, whose text is `text`.
///
/// Fails like [`Context::load_actions`], naming the file.
fn parse(path: &Path, text: &str) -> Result<Actions<ActionName>> {
    let bad = |why: String| {
        let message = format!("the actions at {} don't bind: {why}", path.display());
        Error::new(gg_core::codes::ACTIONS_BAD_FILE, message)
    };
    let all: Vec<ListedAction> = (ron::Options::default())
        .with_default_extension(Extensions::IMPLICIT_SOME)
        .from_str(text)
        .map_err(|error| bad(error.to_string()))?;
    let mut actions = Actions::default();
    for (at, listed) in all.iter().enumerate() {
        let name = &listed.name;
        if name.is_empty() {
            return Err(bad(format!("action {} has no name", at + 1)));
        }
        if all[..at].iter().any(|before| before.name == *name) {
            return Err(bad(format!(
                "`{name}` is listed twice; list each action once, with all its bindings"
            )));
        }
        if listed.bindings.is_empty() {
            return Err(bad(format!("`{name}` has no binding")));
        }
        // Check the interner's limits before keeping the file's string for the run.
        super::ActionSymbol::try_intern(name).map_err(|error| bad(format!("{error:#}")))?;
        let action = ActionName::new(name);
        for sources in &listed.bindings {
            let binding =
                binding(listed.kind, sources).map_err(|why| bad(format!("`{name}`: {why}")))?;
            actions
                .bind(action, binding)
                .map_err(|error| bad(format!("{error:#}")))?;
        }
        if let Some(does) = &listed.does {
            actions.describe(action, does.clone());
        }
    }
    Ok(actions)
}

/// The binding of `kind` that reads `sources`, or why there's none.
fn binding(kind: Kind, sources: &[ListedSource]) -> std::result::Result<Binding, String> {
    match (kind, sources) {
        (Kind::Point, [ListedSource::Pointer]) => return Ok(Binding::Pointer),
        (Kind::Point, _) => return Err("a point's binding is `[pointer]`".to_owned()),
        _ => {}
    }
    let sources: Vec<Source> = sources
        .iter()
        .map(ListedSource::source)
        .collect::<std::result::Result<_, _>>()?;
    Ok(match (kind, &sources[..]) {
        (Kind::Button, &[source]) => Binding::Button(source),
        (Kind::Axis, &[negative, positive]) => Binding::Axis { negative, positive },
        (Kind::Axis2, &[left, right, down, up]) => Binding::Axis2 {
            x: [left, right],
            y: [down, up],
        },
        (kind, sources) => {
            let wants = match kind {
                Kind::Button => "a button's binding has 1 source",
                Kind::Axis => "an axis's binding has 2 sources, its negative then its positive",
                Kind::Axis2 => "a pair of axes' binding has 4 sources: left, right, down and up",
                Kind::Point => unreachable!("bound above"),
            };
            return Err(format!("{wants}, not {}", sources.len()));
        }
    })
}

/// An action as the file lists it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedAction {
    name: String,
    kind: Kind,
    #[serde(default)]
    does: Option<String>,
    bindings: Vec<Vec<ListedSource>>,
}

/// An action's kind, as the tool API names it.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Button,
    Axis,
    Axis2,
    Point,
}

/// A source, as the tool API names it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedSource {
    Key(String),
    Button(ListedButton),
    PadButton(ListedPadButton),
    PadStick(ListedSide, ListedDirection),
    PadTrigger(ListedSide),
    Pointer,
}

impl ListedSource {
    /// Fails, saying why, if it's a key no key is named, or the pointer, which binds only a point.
    pub(super) fn source(&self) -> std::result::Result<Source, String> {
        let side = |side: &ListedSide| match side {
            ListedSide::Left => (Stick::Left, Trigger::Left),
            ListedSide::Right => (Stick::Right, Trigger::Right),
        };
        Ok(match self {
            Self::Key(name) => Source::Key(Key::from_name(name).ok_or_else(|| {
                format!("no key is named `{name}`; keys go by their position, as `KeyW` or `Space`")
            })?),
            Self::Button(button) => Source::Button(match *button {
                ListedButton::Left => MouseButton::Left,
                ListedButton::Right => MouseButton::Right,
                ListedButton::Middle => MouseButton::Middle,
                ListedButton::Back => MouseButton::Back,
                ListedButton::Forward => MouseButton::Forward,
                ListedButton::Other(number) => MouseButton::Other(number),
            }),
            Self::PadButton(button) => Source::PadButton(PadButton::ALL[*button as usize]),
            Self::PadStick(stick, direction) => Source::PadStick(
                side(stick).0,
                match direction {
                    ListedDirection::Left => Direction::Left,
                    ListedDirection::Right => Direction::Right,
                    ListedDirection::Down => Direction::Down,
                    ListedDirection::Up => Direction::Up,
                },
            ),
            Self::PadTrigger(trigger) => Source::PadTrigger(side(trigger).1),
            Self::Pointer => return Err("the pointer binds only a point's action".to_owned()),
        })
    }
}

impl From<Source> for ListedSource {
    fn from(source: Source) -> Self {
        match source {
            Source::Key(key) => Self::Key(key.name().to_owned()),
            Source::Button(button) => Self::Button(match button {
                MouseButton::Left => ListedButton::Left,
                MouseButton::Right => ListedButton::Right,
                MouseButton::Middle => ListedButton::Middle,
                MouseButton::Back => ListedButton::Back,
                MouseButton::Forward => ListedButton::Forward,
                MouseButton::Other(number) => ListedButton::Other(number),
            }),
            Source::PadButton(button) => Self::PadButton(ListedPadButton::ALL[button as usize]),
            Source::PadStick(stick, direction) => Self::PadStick(
                match stick {
                    Stick::Left => ListedSide::Left,
                    Stick::Right => ListedSide::Right,
                },
                match direction {
                    Direction::Left => ListedDirection::Left,
                    Direction::Right => ListedDirection::Right,
                    Direction::Down => ListedDirection::Down,
                    Direction::Up => ListedDirection::Up,
                },
            ),
            Source::PadTrigger(trigger) => Self::PadTrigger(match trigger {
                Trigger::Left => ListedSide::Left,
                Trigger::Right => ListedSide::Right,
            }),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// A pad's button, in the order of [`PadButton::ALL`].
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedPadButton {
    South,
    East,
    North,
    West,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    #[serde(rename = "dpad_up")]
    DPadUp,
    #[serde(rename = "dpad_down")]
    DPadDown,
    #[serde(rename = "dpad_left")]
    DPadLeft,
    #[serde(rename = "dpad_right")]
    DPadRight,
}

impl ListedPadButton {
    /// Every button, in order.
    const ALL: [Self; 17] = [
        Self::South,
        Self::East,
        Self::North,
        Self::West,
        Self::LeftShoulder,
        Self::RightShoulder,
        Self::LeftTrigger,
        Self::RightTrigger,
        Self::Select,
        Self::Start,
        Self::Mode,
        Self::LeftThumb,
        Self::RightThumb,
        Self::DPadUp,
        Self::DPadDown,
        Self::DPadLeft,
        Self::DPadRight,
    ];
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ListedDirection {
    Left,
    Right,
    Down,
    Up,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Controls;

    const FILE: &str = r#"[
        (
            name: "Jump",
            kind: button,
            does: "Jumps",
            bindings: [[key("Space")], [pad_button(dpad_up)], [button(other(9))]],
        ),
        (
            name: "Walk",
            kind: axis,
            bindings: [[pad_trigger(left), pad_trigger(right)]],
        ),
        (
            name: "Steer",
            kind: axis2,
            bindings: [[key("KeyA"), key("KeyD"), key("KeyS"), key("KeyW")],
                [pad_stick(left, left), pad_stick(left, right), pad_stick(left, down),
                    pad_stick(left, up)]],
        ),
    ]"#;

    fn parsed(text: &str) -> Result<Actions<ActionName>> {
        parse(Path::new("actions.ron"), text)
    }

    /// The file binds each action by name, of its kind, with what it does, as `gg actions` lists
    /// it.
    #[test]
    fn a_file_binds_actions_by_name() {
        let actions = parsed(FILE).expect("bound");
        let Controls {
            bindings,
            described,
            others,
        } = actions.controls();
        let names: Vec<&str> = bindings.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["Jump", "Jump", "Jump", "Walk", "Steer", "Steer"],
            "Debug writes names bare"
        );
        assert_eq!(bindings[0].1, Binding::Button(Source::Key(Key::Space)));
        assert_eq!(
            bindings[1].1,
            Binding::Button(Source::PadButton(PadButton::DPadUp))
        );
        let other = Source::Button(MouseButton::Other(9));
        assert_eq!(bindings[2].1, Binding::Button(other));
        let (negative, positive) = (Trigger::Left, Trigger::Right);
        let (negative, positive) = (Source::PadTrigger(negative), Source::PadTrigger(positive));
        assert_eq!(bindings[3].1, Binding::Axis { negative, positive });
        assert_eq!(
            (bindings[4].1, bindings[5].1),
            (Binding::WASD, Binding::stick(Stick::Left))
        );
        assert_eq!(described, [("Jump".to_owned(), "Jumps".to_owned())]);
        assert!(others.is_empty());
        assert_eq!(ActionName::new("Jump"), "Jump");
        assert_eq!(
            ActionName::new("Jump").name().as_ptr(),
            ActionName::new("Jump").name().as_ptr()
        );
    }

    /// A point is bound to the pointer, which the tool API lists as its source.
    #[test]
    fn a_file_binds_a_point_to_the_pointer() {
        let text = "[(name: \"Point\", kind: point, bindings: [[pointer]])]";
        let actions = parsed(text).expect("bound");
        let point = ("Point".to_owned(), Binding::Pointer);
        assert_eq!(actions.controls().bindings, [point]);
    }

    /// A file that doesn't bind is refused whole, saying why.
    #[test]
    fn a_file_that_doesn_t_bind_is_refused() {
        let jump = |kind: &str, bindings: &str| {
            format!("[(name: \"Jump\", kind: {kind}, bindings: [{bindings}])]")
        };
        let long = jump("button", "[key(\"Space\")]").replace("Jump", &"A".repeat(4097));
        assert_eq!(parsed(&long).unwrap_err().code(), "actions.bad_file");
        for (text, why) in [
            ("(", "isn't RON"),
            (
                &*jump("button", "[key(\"Space\"), key(\"KeyW\")]"),
                "1 source",
            ),
            (&*jump("axis", "[key(\"Space\")]"), "2 sources"),
            (&*jump("axis2", "[key(\"KeyA\")]"), "4 sources"),
            (
                &*jump("button", "[key(\"Spacebar\")]"),
                "no key is named `Spacebar`",
            ),
            (&*jump("button", ""), "no binding"),
            (
                &*jump("button", "[pad_trigger(left)]"),
                "goes part of the way",
            ),
            (
                &*jump("axis", "[key(\"KeyA\"), key(\"KeyA\")]"),
                "both the negative",
            ),
            (&*jump("jump", "[key(\"Space\")]"), "`jump`"),
            (
                "[(name: \"Jump\", kind: button, bindings: [], keys: [])]",
                "`keys`",
            ),
            (
                &format!(
                    "{}, {}",
                    jump("button", "[key(\"Space\")]").trim_end_matches(']'),
                    jump("button", "[key(\"KeyW\")]").trim_start_matches('[')
                ),
                "listed twice",
            ),
            (
                "[(name: \"\", kind: button, bindings: [[key(\"Space\")]])]",
                "no name",
            ),
            (&*jump("point", "[key(\"Space\")]"), "`[pointer]`"),
            (&*jump("point", "[pointer, pointer]"), "`[pointer]`"),
            (&*jump("button", "[pointer]"), "binds only a point"),
        ] {
            let error = parsed(text).expect_err(why);
            assert_eq!(error.code(), "actions.bad_file", "{why}");
            let message = format!("{error:#}");
            assert!(message.contains("actions.ron"), "{message}");
            if why != "isn't RON" {
                assert!(message.contains(why), "{why}: {message}");
            }
        }
    }

    /// Every source writes as the file names it, and reads back.
    #[test]
    fn a_source_writes_as_the_file_reads_it() {
        let buttons = PadButton::ALL.map(Source::PadButton);
        let others = [
            (Source::Key(Key::SuperLeft), r#"key("SuperLeft")"#),
            (Source::Button(MouseButton::Back), "button(back)"),
            (Source::Button(MouseButton::Other(9)), "button(other(9))"),
            (Source::PadButton(PadButton::DPadUp), "pad_button(dpad_up)"),
            (
                Source::PadStick(Stick::Right, Direction::Down),
                "pad_stick(right,down)",
            ),
            (Source::PadTrigger(Trigger::Left), "pad_trigger(left)"),
        ];
        for (source, text) in others {
            let written = ron::to_string(&ListedSource::from(source)).expect("written");
            assert_eq!(written, text);
        }
        for source in buttons.into_iter().chain(others.map(|(source, _)| source)) {
            let written = ron::to_string(&ListedSource::from(source)).expect("written");
            let read: ListedSource = ron::from_str(&written).expect("read");
            assert_eq!(read.source(), Ok(source), "{written}");
        }
    }

    /// A development build binds the file again as it's saved, letting go of what was held. A
    /// file that doesn't bind leaves the actions as they were, and one deleted binds none.
    #[cfg(feature = "dev")]
    #[test]
    fn a_saved_file_binds_again_and_lets_go_of_what_was_held() {
        use gg_core::math::Vec2;

        let press = |key| crate::Event::Key {
            key,
            pressed: true,
            repeat: false,
        };
        let scratch = crate::dirs::tests::Scratch::new("action-file");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("actions.ron");
        let mut cx = Context::seeded(1).root(&scratch.0);
        let mut actions = cx.load_actions(&path).expect("none yet");
        assert!(actions.controls().bindings.is_empty());
        std::fs::write(&path, FILE).expect("written");
        let mut changes = Vec::new();
        actions.look(&mut cx, |change| changes.push(change));
        assert!(changes.is_empty());
        actions.event_shared(&mut cx, &press(Key::KeyW), |change| changes.push(change));
        let steer = ActionName::new("Steer");
        assert_eq!(changes, [Change::Axis2(steer, Vec2::Y)]);
        actions.describe_control(crate::Control::Scroll, "Zooms");
        // Steer goes to the arrows. Another length, so the stamp differs within a clock tick.
        let arrows = FILE.replace(
            "key(\"KeyA\"), key(\"KeyD\"), key(\"KeyS\"), key(\"KeyW\")",
            "key(\"ArrowLeft\"), key(\"ArrowRight\"), key(\"ArrowDown\"), key(\"ArrowUp\")",
        );
        std::fs::write(&path, &arrows).expect("written");
        changes.clear();
        cx.player.queued.clear();
        actions.watch.as_mut().expect("watched").looked = None;
        actions.look(&mut cx, |change| changes.push(change));
        assert_eq!(changes, [Change::Axis2(steer, Vec2::ZERO)], "let go");
        let let_go = crate::player_input::PlayerInput::Action {
            player: 0,
            action: "Steer".into(),
            value: Vec2::ZERO,
        };
        assert_eq!(cx.player.queued, [let_go], "scripts read it");
        assert_eq!(actions.controls().bindings[4].1, Binding::ARROWS);
        assert_eq!(
            actions.controls().others.len(),
            1,
            "controls described apart stay"
        );
        std::fs::write(&path, "[(").expect("written");
        actions.watch.as_mut().expect("watched").looked = None;
        actions.look(&mut cx, |_| ());
        assert_eq!(
            actions.controls().bindings[4].1,
            Binding::ARROWS,
            "as they were"
        );
        std::fs::remove_file(&path).expect("removed");
        actions.watch.as_mut().expect("watched").looked = None;
        actions.look(&mut cx, |_| ());
        assert!(actions.controls().bindings.is_empty(), "deleted");
    }

    /// Hot-reload enforces the 1 MiB bound, warns once on persistent read or parse errors instead
    /// of retrying silently or spamming, and clears the latch once the file changes or loads.
    #[cfg(feature = "dev")]
    #[test]
    fn hot_reload_caps_size_and_warns_once_on_persistent_errors() {
        let scratch = crate::dirs::tests::Scratch::new("action-file-reload-errors");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let path = scratch.0.join("actions.ron");
        std::fs::write(&path, FILE).expect("written");
        let mut cx = Context::seeded(1).root(&scratch.0);
        let mut actions = cx.load_actions(&path).expect("loaded");
        let original = actions.controls().bindings.clone();

        let look_now = |actions: &mut ActionFile, cx: &mut Context| {
            actions.watch.as_mut().expect("watched").looked = None;
            actions.look(cx, |_| ());
        };
        let logged = crate::test_support::logged();
        let take_codes = || logged.codes.try_iter().collect::<Vec<_>>();

        // Oversized file (> 1 MiB) is rejected once and leaves bindings intact.
        std::fs::write(&path, vec![b' '; MOST as usize + 1]).expect("written");
        look_now(&mut actions, &mut cx);
        look_now(&mut actions, &mut cx);
        assert_eq!(actions.controls().bindings, original);
        assert_eq!(take_codes(), ["actions.bad_file"]);

        // Invalid UTF-8 (`InvalidData`) warns once and does not spin silently.
        std::fs::write(&path, [0xff_u8, 0xfe]).expect("written");
        look_now(&mut actions, &mut cx);
        look_now(&mut actions, &mut cx);
        assert_eq!(actions.controls().bindings, original);
        assert_eq!(take_codes(), ["actions.bad_file"]);

        // Unreadable file (`PermissionDenied`) warns once while unreadable and reloads cleanly
        // once permissions return, even if `(mtime, len)` never changes.
        let single = "[(name: \"Jump\", kind: button, bindings: [[key(\"Space\")]])]";
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(&path, single).expect("written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))
                .expect("chmod 000");
            let unreadable = std::fs::read(&path).is_err();
            if unreadable {
                look_now(&mut actions, &mut cx);
                look_now(&mut actions, &mut cx);
                assert_eq!(actions.controls().bindings, original);
                assert_eq!(take_codes(), ["actions.bad_file"]);
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod 600");
            if unreadable {
                look_now(&mut actions, &mut cx);
                assert_eq!(actions.controls().bindings.len(), 1);
                assert_eq!(take_codes(), [gg_api::events::ACTIONS_BOUND]);
            }
        }

        // Valid save reloads cleanly and resets the latch for any later failure.
        std::fs::write(&path, single).expect("written");
        look_now(&mut actions, &mut cx);
        assert_eq!(actions.controls().bindings.len(), 1);
        let _ = take_codes();

        std::fs::write(&path, [0xff_u8, 0xfe, 0xfd]).expect("written");
        look_now(&mut actions, &mut cx);
        look_now(&mut actions, &mut cx);
        assert_eq!(actions.controls().bindings.len(), 1);
        assert_eq!(take_codes(), ["actions.bad_file"]);
    }

    /// Every action kind and source type in `actions::file` matches `gg_api`'s names and variants.
    #[cfg(feature = "dev")]
    #[test]
    fn schema_matches_gg_api() {
        let kinds = [
            gg_api::ActionKind::Button,
            gg_api::ActionKind::Axis,
            gg_api::ActionKind::Axis2,
            gg_api::ActionKind::Point,
        ];
        for api in kinds {
            let written = ron::to_string(&api).expect("serialized");
            let parsed: Kind = ron::from_str(&written).expect("deserialized");
            let back = match parsed {
                Kind::Button => gg_api::ActionKind::Button,
                Kind::Axis => gg_api::ActionKind::Axis,
                Kind::Axis2 => gg_api::ActionKind::Axis2,
                Kind::Point => gg_api::ActionKind::Point,
            };
            assert_eq!(back, api, "{written}");
        }

        let buttons = [
            gg_api::Button::Left,
            gg_api::Button::Right,
            gg_api::Button::Middle,
            gg_api::Button::Back,
            gg_api::Button::Forward,
            gg_api::Button::Other(9),
        ];
        for api in buttons {
            let written = ron::to_string(&api).expect("serialized");
            let parsed: ListedButton = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&parsed).expect("written"), written);
            let back = match parsed {
                ListedButton::Left => gg_api::Button::Left,
                ListedButton::Right => gg_api::Button::Right,
                ListedButton::Middle => gg_api::Button::Middle,
                ListedButton::Back => gg_api::Button::Back,
                ListedButton::Forward => gg_api::Button::Forward,
                ListedButton::Other(number) => gg_api::Button::Other(number),
            };
            assert_eq!(back, api, "{written}");
        }

        for listed in ListedPadButton::ALL {
            let written = ron::to_string(&listed).expect("serialized");
            let api: gg_api::PadButton = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&api).expect("written"), written);
            let back = match api {
                gg_api::PadButton::South => ListedPadButton::South,
                gg_api::PadButton::East => ListedPadButton::East,
                gg_api::PadButton::North => ListedPadButton::North,
                gg_api::PadButton::West => ListedPadButton::West,
                gg_api::PadButton::LeftShoulder => ListedPadButton::LeftShoulder,
                gg_api::PadButton::RightShoulder => ListedPadButton::RightShoulder,
                gg_api::PadButton::LeftTrigger => ListedPadButton::LeftTrigger,
                gg_api::PadButton::RightTrigger => ListedPadButton::RightTrigger,
                gg_api::PadButton::Select => ListedPadButton::Select,
                gg_api::PadButton::Start => ListedPadButton::Start,
                gg_api::PadButton::Mode => ListedPadButton::Mode,
                gg_api::PadButton::LeftThumb => ListedPadButton::LeftThumb,
                gg_api::PadButton::RightThumb => ListedPadButton::RightThumb,
                gg_api::PadButton::DPadUp => ListedPadButton::DPadUp,
                gg_api::PadButton::DPadDown => ListedPadButton::DPadDown,
                gg_api::PadButton::DPadLeft => ListedPadButton::DPadLeft,
                gg_api::PadButton::DPadRight => ListedPadButton::DPadRight,
            };
            assert_eq!(back as usize, listed as usize, "{written}");
        }

        for api in [gg_api::Stick::Left, gg_api::Stick::Right] {
            let written = ron::to_string(&api).expect("serialized");
            let parsed: ListedSide = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&parsed).expect("written"), written);
            let back = match parsed {
                ListedSide::Left => gg_api::Stick::Left,
                ListedSide::Right => gg_api::Stick::Right,
            };
            assert_eq!(back, api, "{written}");
        }

        for api in [gg_api::Trigger::Left, gg_api::Trigger::Right] {
            let written = ron::to_string(&api).expect("serialized");
            let parsed: ListedSide = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&parsed).expect("written"), written);
            let back = match parsed {
                ListedSide::Left => gg_api::Trigger::Left,
                ListedSide::Right => gg_api::Trigger::Right,
            };
            assert_eq!(back, api, "{written}");
        }

        let directions = [
            gg_api::Direction::Left,
            gg_api::Direction::Right,
            gg_api::Direction::Down,
            gg_api::Direction::Up,
        ];
        for api in directions {
            let written = ron::to_string(&api).expect("serialized");
            let parsed: ListedDirection = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&parsed).expect("written"), written);
            let back = match parsed {
                ListedDirection::Left => gg_api::Direction::Left,
                ListedDirection::Right => gg_api::Direction::Right,
                ListedDirection::Down => gg_api::Direction::Down,
                ListedDirection::Up => gg_api::Direction::Up,
            };
            assert_eq!(back, api, "{written}");
        }

        let sources = [
            gg_api::Source::Key("Space".to_owned()),
            gg_api::Source::Button(gg_api::Button::Other(9)),
            gg_api::Source::PadButton(gg_api::PadButton::DPadUp),
            gg_api::Source::PadStick(gg_api::Stick::Left, gg_api::Direction::Up),
            gg_api::Source::PadTrigger(gg_api::Trigger::Right),
            gg_api::Source::Pointer,
            gg_api::Source::Unbound,
        ];
        for api in sources {
            match &api {
                gg_api::Source::Key(_)
                | gg_api::Source::Button(_)
                | gg_api::Source::PadButton(_)
                | gg_api::Source::PadStick(_, _)
                | gg_api::Source::PadTrigger(_)
                | gg_api::Source::Pointer => {}
                gg_api::Source::Unbound => continue,
            }
            let written = ron::to_string(&api).expect("serialized");
            let parsed: ListedSource = ron::from_str(&written).expect("deserialized");
            assert_eq!(ron::to_string(&parsed).expect("written"), written);
            let round = match parsed {
                ListedSource::Key(key) => gg_api::Source::Key(key),
                ListedSource::Button(button) => gg_api::Source::Button(match button {
                    ListedButton::Left => gg_api::Button::Left,
                    ListedButton::Right => gg_api::Button::Right,
                    ListedButton::Middle => gg_api::Button::Middle,
                    ListedButton::Back => gg_api::Button::Back,
                    ListedButton::Forward => gg_api::Button::Forward,
                    ListedButton::Other(n) => gg_api::Button::Other(n),
                }),
                ListedSource::PadButton(button) => {
                    ron::from_str::<gg_api::PadButton>(&ron::to_string(&button).expect("written"))
                        .map(gg_api::Source::PadButton)
                        .expect("pad button")
                }
                ListedSource::PadStick(side, dir) => gg_api::Source::PadStick(
                    match side {
                        ListedSide::Left => gg_api::Stick::Left,
                        ListedSide::Right => gg_api::Stick::Right,
                    },
                    match dir {
                        ListedDirection::Left => gg_api::Direction::Left,
                        ListedDirection::Right => gg_api::Direction::Right,
                        ListedDirection::Down => gg_api::Direction::Down,
                        ListedDirection::Up => gg_api::Direction::Up,
                    },
                ),
                ListedSource::PadTrigger(side) => gg_api::Source::PadTrigger(match side {
                    ListedSide::Left => gg_api::Trigger::Left,
                    ListedSide::Right => gg_api::Trigger::Right,
                }),
                ListedSource::Pointer => gg_api::Source::Pointer,
            };
            assert_eq!(round, api, "{written}");
        }
    }
}
