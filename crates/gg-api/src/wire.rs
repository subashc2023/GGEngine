//! Wire framing, method catalog, session files, failures, and challenge handshake.

use std::fmt;
use std::fs;
use std::io::{self, BufRead, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use gg_diag::About;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

/// The most bytes a line may have, not counting its line break.
///
/// Past it, the reader drops the connection.
pub const MAX_LINE: usize = 16 << 20;

/// The most requests a connection has in flight, read and not yet answered.
///
/// Past it, the game reads no more until an answer is written. TCP then holds back a client that
/// outpaces the answers, instead of the game holding requests in memory. [`Client`](crate::Client)
/// has one at a time.
pub const MOST_IN_FLIGHT: usize = 16;

/// The most bytes of each of a connection's first two lines, its `hello` and `prove`, not counting
/// the line break.
///
/// Past it, the game closes the connection unanswered. The request's fields with the largest `id`
/// take under 100, the nonce 64, and a grant of every capability by name under 100. Over 3.7 KiB is
/// left for the client's name and the component types a grant names.
pub const MAX_HELLO: usize = 4 << 10;

/// A method a game serves, as the [table](crate#methods) lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Method {
    pub name: &'static str,
    /// Whether it changes nothing, so a client may send it again whether or not the first was
    /// taken ([`changes`]).
    pub reads: bool,
    /// The capabilities a connection's grant needs for it, by name, whatever its params.
    ///
    /// Its params may narrow `read` or `write` to a type, or need more ([Grants](crate#grants)).
    pub needs: &'static [&'static str],
    /// What it does, in a few words, as the table says.
    pub does: &'static str,
}

impl Method {
    const fn reading(
        name: &'static str,
        needs: &'static [&'static str],
        does: &'static str,
    ) -> Self {
        Self {
            name,
            reads: true,
            needs,
            does,
        }
    }

    const fn changing(
        name: &'static str,
        needs: &'static [&'static str],
        does: &'static str,
    ) -> Self {
        Self {
            name,
            reads: false,
            needs,
            does,
        }
    }
}

/// The methods a game serves, in the [table](crate#methods)'s order: the one list of them.
///
/// The table, [`METHODS`], [`changes`], a game's grant checks and parser, and gg's MCP tools are
/// checked against it or built from it.
pub const METHOD_TABLE: [Method; 46] = [
    Method::reading("hello", &[], "opens a connection"),
    Method::reading("prove", &[], "proves the client holds the token"),
    Method::reading("ping", &[], "answers at once, frames or not"),
    Method::reading("status", &[], "answers the game's state"),
    Method::changing("pause", &["play"], "pauses the simulation"),
    Method::changing("resume", &["play"], "resumes the simulation"),
    Method::changing("play", &["play"], "plays a copy of the world as edited"),
    Method::changing("stop", &["play"], "brings back the world as edited"),
    Method::changing("step", &["play"], "runs ticks, then pauses"),
    Method::changing(
        "scene",
        &["scene"],
        "opens, saves or empties the open scene",
    ),
    Method::changing("capture", &["view"], "writes a PNG or reads a pixel"),
    Method::changing("frames", &["view", "files"], "captures frames in a row"),
    Method::changing("view", &["view"], "publishes each frame's view"),
    Method::changing("input", &["input"], "hands the layers input"),
    Method::changing("press", &["input"], "clicks a UI's node"),
    Method::reading("actions", &["input"], "lists the layers' controls"),
    Method::changing(
        "viewport",
        &["view"],
        "sets the view settings clients share",
    ),
    Method::changing("overlays", &["view"], "turns debug overlays on and off"),
    Method::reading("pick", &["view"], "answers the entity at a pixel"),
    Method::reading(
        "cast",
        &["view"],
        "casts a ray through a pixel, or a line through a 2D world",
    ),
    Method::reading("world_to_screen", &["view"], "finds a point in the view"),
    Method::reading("images", &["view"], "lists the images a frame makes"),
    Method::changing(
        "spectrogram",
        &["read", "files"],
        "draws a sound's spectrogram",
    ),
    Method::changing(
        "fit_sound",
        &["read", "files"],
        "fits a sound file to a recording",
    ),
    Method::changing(
        "refine_sound",
        &["read", "files"],
        "refines a sound file's numbers",
    ),
    Method::reading("entities", &["read"], "lists entities"),
    Method::reading("entity", &["read"], "answers an entity whole"),
    Method::reading("get", &["read"], "reads a component's field"),
    Method::reading("explain", &["read"], "compares a field with its sources"),
    Method::reading("types", &["read"], "describes the component types"),
    Method::reading("hash", &["read"], "hashes the world"),
    Method::reading("cells", &["read"], "answers the world's cells"),
    Method::reading("assets", &["read"], "lists the assets"),
    Method::reading("ui", &["read"], "lists the UIs, laid out"),
    Method::changing("snapshot", &["snapshot"], "saves the world as a file"),
    Method::changing("patch", &["patch"], "applies a patch of the game's code"),
    Method::changing("apply", &["write"], "applies an edit"),
    Method::changing(
        "save_prefab",
        &["write", "scene"],
        "saves an entity as a prefab",
    ),
    Method::changing("undo", &["write"], "undoes an author's last edit"),
    Method::changing("redo", &["write"], "redoes the last edit undone"),
    Method::reading("edits", &["read"], "lists authors' edits"),
    Method::reading("logs", &["read"], "answers the game's log events"),
    Method::reading("system", &["read"], "answers what the machine is doing"),
    Method::changing("note", &["note"], "logs a client's event"),
    Method::changing("quit", &["quit"], "ends the run"),
    Method::changing("debug", &["debug"], "debugs the game's scripts"),
];

/// The methods' names, in [`METHOD_TABLE`]'s order.
///
/// `api.unknown_method` lists them. gg's commands and MCP tools check theirs against it.
pub const METHODS: [&str; METHOD_TABLE.len()] = {
    let mut names = [""; METHOD_TABLE.len()];
    let mut at = 0;
    while at < names.len() {
        names[at] = METHOD_TABLE[at].name;
        at += 1;
    }
    names
};

/// The method a game serves by `name`, if any.
pub fn method(name: &str) -> Option<&'static Method> {
    METHOD_TABLE.iter().find(|method| method.name == name)
}

/// The revision of what `gg` and a game's engine rely on of each other.
///
/// The session file names it ([`Session::protocol`]), and so does `prove`'s answer
/// ([`Welcome::protocol`]). `gg` warns of a game whose revision isn't its own (`gg.protocol`). A
/// [`Client`](crate::Client) adds both revisions to a refusal a mismatch may explain.
///
/// Bump it for a change after which one side would refuse or misread what the other sends:
///
/// - a method, a request's field, or a variant of what a request holds, added. A game refuses each
///   one its engine doesn't know ([Wire](crate#wire)), so `gg` leaves an added field out unless
///   it's asked for;
/// - a variant added to what an answer holds, which a client reading it as its type refuses;
/// - a method, parameter, answer or session-file field, or error code, renamed, removed or changed
///   in meaning;
/// - a change to the flags `gg` starts a game with, or to the snapshot files it reads.
///
/// A field added to an answer or the session file needs no bump: readers ignore fields they don't
/// know, and take a missing field's default.
pub const PROTOCOL: u32 = 15;

/// A running game's session file: where it serves the API.
///
/// The game's development build writes it in `sessions` beside its executable as the API starts,
/// and removes it as the run ends. A file a crash or kill leaves names an address that refuses
/// connections. Only the game's user can read it: mode 0600 on Unix, a DACL for only its owner on
/// Windows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// The app's name, as `App::new` gives it, such as `Sandbox`.
    pub app: String,
    pub pid: u32,
    /// On the loopback.
    pub address: SocketAddr,
    /// The key of `hello`'s proofs ([Hello](crate#hello)). It never crosses the socket.
    ///
    /// Only processes that can read the file, the user's own, can then talk to the game.
    pub token: String,
    /// The run's JSON log, unless it couldn't be created.
    pub log: Option<PathBuf>,
    /// The engine's version and build, such as `0.1.0 debug`.
    pub engine: String,
    /// Where `main` is in the process.
    ///
    /// `dx tools hotpatch` builds a patch against it (`--aslr-reference`), because the OS loads the
    /// executable elsewhere each run. It's 0 in a build that can't take patches:
    ///
    /// - one exporting no `main` (cargo's for Windows or Linux);
    /// - one without debug assertions, which subsecond needs to look a patch up.
    ///
    /// cargo's macOS debug build exports `main`, but only patches of `dx build --fat-binary`'s
    /// build suit it.
    pub aslr_reference: u64,
    /// Its player in a lockstep session: 0 for the host and 1 for the joiner.
    ///
    /// `None` for a game on its own, or from an engine older than lockstep.
    #[serde(default)]
    pub player: Option<u8>,
    /// The project manifest's path, as the game named it.
    ///
    /// Tools inside the project reach the manifest by it. `None` for an app that isn't a project,
    /// or from an engine older than projects.
    #[serde(default)]
    pub project: Option<PathBuf>,
    /// The [`PROTOCOL`] the game's engine was built with; `None` from an engine older than it.
    #[serde(default)]
    pub protocol: Option<u32>,
    /// Whether a `patch` can restart the game in place ([`Patch::restart`](crate::Patch::restart)).
    ///
    /// It can when the game names the function that builds it (`App::hot`) and its flags let it. A
    /// lockstep peer's flags do, with its peer. False from an engine older than this field.
    #[serde(default)]
    pub hot: bool,
    /// Why a game that names that function can't restart in place, if it can't, as for a rollback
    /// peer.
    ///
    /// It's the refusal a `patch` with `restart` answers, `api.restart`, saying why. `gg run` tells
    /// it as it rebuilds instead. `None` from an engine older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold: Option<Failure>,
}

impl Session {
    /// The directory of the session file of a game whose executable is in `exe_dir`.
    pub fn dir(exe_dir: &Path) -> PathBuf {
        exe_dir.join("sessions")
    }

    /// The session file's name for app `app` in process `pid`, such as `sandbox-1234.json`.
    ///
    /// The app's name is in lower case, with each character except ASCII letters and digits made a
    /// `-`, like its log's name.
    pub fn file_name(app: &str, pid: u32) -> String {
        let app: String = app
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        format!("{app}-{pid}.json")
    }

    /// The sessions whose files are in `dir`, with their paths, in name order.
    ///
    /// None if `dir` can't be read. A file not owned by the current user or that isn't a session's
    /// is skipped without deleting it, as one being written is.
    pub fn list(dir: &Path) -> Vec<(PathBuf, Self)> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut sessions: Vec<_> = entries
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.extension()? != "json" {
                    return None;
                }
                let bytes = crate::private::read_owned(&path).ok()??;
                let session = serde_json::from_slice(&bytes).ok()?;
                Some((path, session))
            })
            .collect();
        sessions.sort_by(|(a, _), (b, _)| a.cmp(b));
        sessions
    }
}

/// A request, a line of JSON; its answer has its `id`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    /// `null`, and left out, for a method that takes nothing.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
    /// Makes sending the request again safe.
    ///
    /// A request of the same method and key as one the game already took, from any client, gets
    /// that one's answer when it comes, and isn't done again. The game keeps the last
    /// [`KEPT_KEYS`] answered, and every one under way, until it starts again ([`Welcome::keys`]).
    /// A request its connection isn't granted is refused first ([Grants](crate#grants)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Whether the request is sent again, with its `key`.
    ///
    /// Then it's done only as an answer kept. It fails with `api.forgotten`, doing nothing, for a
    /// key the game no longer keeps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

/// How many [`Request::key`]s a game keeps the answers of.
pub const KEPT_KEYS: usize = 64;

/// An answer to a request, a line of JSON: its result, or the error it failed with.
#[derive(Debug, Deserialize)]
pub struct Answer {
    pub id: u64,
    /// The result's JSON, as the game wrote it, including `null`, as an `undo` with nothing to undo
    /// answers.
    #[serde(default, deserialize_with = "present")]
    pub result: Option<Box<RawValue>>,
    #[serde(default)]
    pub error: Option<Failure>,
}

/// The line answering request `id`, with its result's JSON or its error.
pub fn answer_line(id: u64, answer: Result<&str, &Failure>) -> String {
    match answer {
        Ok(result) => format!("{{\"id\":{id},\"result\":{result}}}\n"),
        Err(failure) => {
            let failure = serde_json::to_string(failure).expect("strings always serialize");
            format!("{{\"id\":{id},\"error\":{failure}}}\n")
        }
    }
}

/// Reads a line without its `\n` or `\r\n`.
///
/// Returns `None` once the stream ends, even partway through a line, as a connection cut short
/// does.
///
/// Fails with `InvalidData` for a line of more than [`MAX_LINE`] bytes, or one that isn't UTF-8.
pub fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = MAX_LINE as u64 + 1;
    reader.by_ref().take(limit).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        if line.len() >= MAX_LINE {
            let message = format!("a line of more than {MAX_LINE} bytes");
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        return Ok(None);
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// An error as the API gives it: a stable code, a dotted name such as `ecs.no_entity`, a message
/// saying what happened, naming what it's about, and what it's about as data, where that's known.
///
/// Its JSON is `{"code":...,"message":...,"about":{...}}`, `about` left out when nothing is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
    /// What the failure concerns: an entity, an asset, a file's line, a component's field.
    ///
    /// `None` when nothing is known, and from an engine older than this field.
    #[serde(default, skip_serializing_if = "unknown")]
    pub about: Option<Box<About>>,
    /// For `gg wait` only, the edits its crashes or hangs may have lost, by process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits_at_risk: Option<Box<[crate::events::EditsAtRisk]>>,
}

impl Failure {
    /// A failure of `code` that says `message`, about nothing known.
    ///
    /// `code` is a code's text, or a [`gg_diag::Code`].
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            about: None,
            edits_at_risk: None,
        }
    }

    /// With what the failure is about, in place of what it was about. An empty `about` clears it.
    #[must_use]
    pub fn with_about(mut self, about: About) -> Self {
        self.about = (!about.is_empty()).then(|| Box::new(about));
        self
    }
}

/// Whether `about` says nothing, so that a failure's JSON leaves it out.
fn unknown(about: &Option<Box<About>>) -> bool {
    about.as_deref().is_none_or(About::is_empty)
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// What `hello` takes: a connection's first request ([Hello](crate#hello)).
///
/// The game refuses any other first request with `api.unauthorized`, and a malformed nonce with
/// `api.bad_request`, and closes the connection.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    /// The client's nonce ([`nonce`]), fresh for the connection.
    pub nonce: String,
    /// The client: the author of the connection's edits, which its `undo` and `redo` step through.
    ///
    /// It's `api` without one. Connections of one name share their edits, so a client undoes its
    /// own edits across connections, as each of `gg`'s commands does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The capabilities the connection is kept to ([Grants](crate#grants)).
    ///
    /// They are `read` and `write` of the whole world or of one component type, as `read:Shard`,
    /// and `play`, `input`, `view`, `scene`, `snapshot`, `debug`, `patch`, `files`, `note` and
    /// `quit`. Without the field, the connection has every one. An unknown capability fails the
    /// `hello` with `grant.unknown`, closing the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Vec<String>>,
}

/// What `hello` answers: the game's nonce, and its proof that it holds the token
/// ([Hello](crate#hello)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    /// The game's nonce ([`nonce`]), fresh for the connection.
    pub nonce: String,
    /// The game's proof ([`proof`] with [`Side::Game`]).
    pub proof: String,
}

impl Challenge {
    /// The game's answer to a `hello` with the client's nonce `client`, under `token`.
    ///
    /// It draws the game's nonce.
    ///
    /// # Errors
    ///
    /// - The OS gives no random numbers.
    pub fn new(token: &str, client: &str) -> io::Result<Self> {
        let nonce = nonce()?;
        let proof = proof(token, Side::Game, client, &nonce);
        Ok(Self { nonce, proof })
    }
}

/// What `prove` takes: a connection's second request, the client's proof
/// ([Hello](crate#hello)).
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prove {
    /// The client's proof ([`proof`] with [`Side::Client`]).
    pub proof: String,
}

/// The side of a connection that proves it holds the token ([Hello](crate#hello)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Game,
    Client,
}

/// `side`'s proof that it holds `token`, on a connection of nonces `client` and `game`
/// ([Hello](crate#hello)).
pub fn proof(token: &str, side: Side, client: &str, game: &str) -> String {
    let side = match side {
        Side::Game => "game",
        Side::Client => "client",
    };
    let message = format!("gg-api {side} {client} {game}");
    gg_sha256::hex(&gg_sha256::hmac_sha256(
        token.as_bytes(),
        message.as_bytes(),
    ))
}

/// Whether `given` is `side`'s [`proof`], in time independent of where they first differ.
///
/// So a refusal's timing can't leak the proof. Only a length mismatch returns early, and the
/// length, 64, is no secret. `black_box` keeps the compiler from ending the loop early, as far as
/// std's best effort goes.
pub fn proves(token: &str, side: Side, client: &str, game: &str, given: &str) -> bool {
    let proof = proof(token, side, client, game);
    let (given, proof) = (given.as_bytes(), proof.as_bytes());
    given.len() == proof.len()
        && (given.iter().zip(proof))
            .fold(0, |differ, (a, b)| std::hint::black_box(differ | (a ^ b)))
            == 0
}

/// A fresh nonce: 32 bytes from the OS's secure source, as 64 lowercase hex digits.
///
/// # Errors
///
/// - The OS gives no random numbers.
pub fn nonce() -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| io::Error::other(format!("the OS gave no random numbers: {error}")))?;
    Ok(gg_sha256::hex(&bytes))
}

/// Whether `text` has a [`nonce`]'s shape: 64 lowercase hex digits.
pub fn is_nonce(text: &str) -> bool {
    text.len() == 64 && (text.bytes()).all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// What `prove` answers: the game the connection reaches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub app: String,
    pub pid: u32,
    /// As [`Session::engine`].
    pub engine: String,
    /// As [`Session::log`].
    pub log: Option<PathBuf>,
    /// Whether the game does a request with a [`Request::key`] once.
    ///
    /// A game of an older engine, without the field, ignores keys.
    #[serde(default)]
    pub keys: bool,
    /// The [`PROTOCOL`] the game's engine was built with, as [`Session::protocol`].
    ///
    /// `None` from an engine older than this field. [`Client`](crate::Client) then keeps the
    /// session file's.
    #[serde(default)]
    pub protocol: Option<u32>,
}

/// Whether `method` may change the game, its world, run or files.
///
/// Every method except the reads ([`Method::reads`]) may, an unknown one too. An unanswered request
/// of such a method may have applied, so it's sent again only once a read says it hasn't.
pub fn changes(method: &str) -> bool {
    self::method(method).is_none_or(|method| !method.reads)
}

/// What an unanswered `method`'s error adds ([`Client::call`](crate::Client::call)): that it may
/// have applied, if it [`changes`] the game.
pub fn unanswered(method: &str) -> &'static str {
    if changes(method) {
        "; the game may have taken it, and it may yet apply, or have applied: read what it changes \
         before sending it again, or send it with the same `key`, which the game does once"
    } else {
        ""
    }
}

/// What a refusal of what a game's engine doesn't know adds, from a game of revision `theirs`
/// ([`Client::call`](crate::Client::call)): both revisions, if `theirs` isn't [`PROTOCOL`].
///
/// A game refuses a method, field or variant newer than its engine as it refuses a typo
/// ([Wire](crate#wire)). So the error says which side is older, and what to rebuild.
pub(crate) fn revisions(theirs: Option<u32>) -> Option<String> {
    let ours = PROTOCOL;
    match theirs {
        Some(theirs) if theirs == ours => None,
        Some(theirs) if theirs > ours => Some(format!(
            "; the game's engine speaks revision {theirs} of the tool API, newer than this \
             client's {ours}, so it may no longer take what this client sends: use a client built \
             against the game's engine"
        )),
        theirs => {
            let theirs = theirs.map_or_else(
                || "no revision of the tool API".to_owned(),
                |theirs| format!("revision {theirs} of the tool API"),
            );
            Some(format!(
                "; the game's engine speaks {theirs}, older than this client's {ours}, so it may \
                 not know what this client sends: rebuild the game against this client's engine"
            ))
        }
    }
}

/// A field that's there, at any JSON, including `null`, which an `Option` would treat as none.
pub(crate) fn present<'de, D, T>(json: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(json).map(Some)
}

pub(crate) fn one() -> u64 {
    1
}

pub(crate) fn page() -> usize {
    100
}

pub(crate) fn yes() -> bool {
    true
}

pub(crate) fn opaque() -> f32 {
    1.0
}

pub(crate) fn is_opaque(opacity: &f32) -> bool {
    *opacity == opaque()
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

pub(crate) fn is_zero(offset: &[f32; 2]) -> bool {
    *offset == [0.0; 2]
}

pub(crate) fn is_no_count(count: &usize) -> bool {
    *count == 0
}
