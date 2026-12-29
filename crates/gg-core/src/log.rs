//! Logging through `tracing`.
//!
//! People get colored console lines. Agents and tools get JSON lines, in a file and in [`EVENTS`]
//! for the tool API.

mod console;
// The OS's calls that walk the stack, behind a safe function.
#[allow(unsafe_code)]
mod frames;

use std::backtrace::Backtrace;
use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, IsTerminal};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tracing::level_filters::LevelFilter;
use tracing::{Dispatch, Level, Metadata, dispatcher, error, info, warn};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::codes;

/// The engine's crates, logged at debug in debug builds unless `RUST_LOG` says otherwise.
const ENGINE_CRATES: [&str; 7] = [
    "gg_core",
    "gg_gpu",
    "gg_renderer",
    "gg_world",
    "gg_sim",
    "gg_engine",
    "gg_relay",
];

/// The target panics log under.
///
/// Every filter passes it, except a filter that names its fields, such as `panic[{code}]=off`.
/// Such a filter outranks the engine's directive.
const PANICS: &str = "panic";

/// The tool API's accepted edits and snapshot boundaries, for recovery after a crash.
///
/// These go only to JSON. A quiet console must still leave `gg wait` the edit numbers.
pub const EDIT_RECEIPTS: &str = "gg_engine::api::receipts";

/// [`Events`]' limits: events, bytes of lines, and bytes of a line.
const MOST_EVENTS: usize = 10_000;
const MOST_BYTES: usize = 8 << 20;
const MOST_LINE: usize = 1 << 20;

/// The most bytes of lines the JSON log's file takes: 1 GiB.
///
/// Past it the file ends with a `log.full` line, and the console and [`EVENTS`] go on. So no run's
/// log fills a disk, as a lockstep host's script printing without end on its joiner would
/// (ARCHITECTURE.md's Trust). A run's start removes earlier runs' files past [`MOST_KEPT`].
const MOST_FILE: u64 = 1 << 30;

/// The most bytes of an app's earlier log files that a run's start keeps: 1 GiB ([`prune`]).
///
/// The newest stays at any size. So an app's flood of lines costs about 2 GiB of disk, and 1 GiB
/// more for each other run of it still going.
const MOST_KEPT: u64 = 1 << 30;

/// How long a log file stays after its last write, at any size: a minute.
///
/// A live run of an older build, which holds no lock, may still be writing it.
const RECENT: Duration = Duration::from_secs(60);

/// The JSON log's last events.
pub static EVENTS: Events = Events::new();

/// Starts this process's logging and returns the log file's path.
///
/// Returns `None` without `dir`. Returns `None` too if the log file can't be made, and warns why.
///
/// Lines go as JSON to [`EVENTS`] and, given `dir`, to a file in it. The file is named by `name`,
/// the time and the process ID. It takes at most 1 GiB of lines, then ends with a `log.full` line.
/// Before making it, the run removes `name`'s earlier files in `dir`, oldest first, past 1 GiB.
/// It keeps the newest, and files written in the last minute or held by a live run. If `console`,
/// lines also go colored to stderr.
///
/// Without `console`, nothing reaches stderr. An embedded game's tool reads both its stderr and its
/// events, so it would show each event twice.
///
/// `RUST_LOG` sets the filter, such as `debug` or `info,gg_gpu=trace`. The default is info, except
/// debug for the engine's crates in debug builds. A value of only targets, such as `gg_gpu=trace`,
/// keeps the default for the other targets. `NO_COLOR` turns colors off. `CLICOLOR_FORCE` turns
/// them on when stderr isn't a terminal.
///
/// Panics log as errors (`log.panic`) before the process ends, even under `off`, and even in work
/// that logs nothing ([`Dispatch::none`]). The JSON log also keeps [`EDIT_RECEIPTS`] under every
/// filter.
///
/// # Panics
///
/// - If logging has already started.
pub fn init(name: &str, dir: Option<&Path>, console: bool) -> Option<PathBuf> {
    let start = Instant::now();
    let rust_log = std::env::var("RUST_LOG").ok();
    let (filter, bad_filter) = filter(rust_log.as_deref());
    let console = console.then(|| {
        tracing_subscriber::fmt::layer()
            .event_format(console::Console::new(start, colors()))
            .fmt_fields(console::SpanFields)
            // Span fields are stored plain; the console format adds its own colors.
            .with_ansi(false)
            .with_writer(io::stderr)
    });
    let mut removed = 0;
    let made = dir.map(|dir| {
        removed = prune(dir, &stem(name), MOST_KEPT);
        create(name, dir)
    });
    let (file, created) = match made {
        Some(Ok((path, file))) => (
            Some(Mutex::new(Filed::new(file, MOST_FILE))),
            Some(Ok(path)),
        ),
        Some(Err(failure)) => (None, Some(Err(failure))),
        None => (None, None),
    };
    let json = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(true)
        .with_file(true)
        .with_line_number(true)
        .with_thread_names(true)
        .with_writer(Tee {
            file,
            events: &EVENTS,
        });
    tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(json)
        .init();
    // The thread may log to none, as unlogged work does, or panic while it logs an event.
    let log = dispatcher::get_default(Dispatch::clone);
    std::panic::set_hook(Box::new(move |info| {
        dispatcher::with_default(&log, || log_panic(info));
    }));

    if let Some(value) = bad_filter {
        warn!(
            code = codes::LOG_FILTER.as_str(),
            value,
            "RUST_LOG isn't a filter, so the default applies; it takes the form `debug` or `info,gg_gpu=trace`"
        );
    }
    if removed > 0 {
        info!(
            removed,
            "Removed the app's {removed} oldest log files, past the 1 GiB of earlier runs' files \
             it keeps"
        );
    }
    match created? {
        Ok(path) => Some(path),
        Err((path, error)) => {
            warn!(
                code = codes::LOG_FILE.as_str(),
                path = %path.display(),
                %error,
                "Can't create the JSON log, so only the console and the events kept in memory log"
            );
            None
        }
    }
}

/// Starts stderr-only logging for a command-line tool.
///
/// Events go to stderr in the console format, without creating a JSON log file or populating
/// [`EVENTS`]. The default filter passes warnings and errors, honors `RUST_LOG` when set, and
/// warns with `log.filter` if `RUST_LOG` isn't a valid filter. `NO_COLOR` and `CLICOLOR_FORCE`
/// control colors as in [`init`].
///
/// # Panics
///
/// - If logging has already started.
pub fn init_tool() {
    let start = Instant::now();
    let rust_log = std::env::var("RUST_LOG").ok();
    let (filter, bad_filter) = tool_filter(rust_log.as_deref());
    let console = tracing_subscriber::fmt::layer()
        .event_format(console::Console::new(start, colors()))
        .fmt_fields(console::SpanFields)
        // Span fields are stored plain; the console format adds its own colors.
        .with_ansi(false)
        .with_writer(io::stderr);
    tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .init();

    if let Some(value) = bad_filter {
        warn!(
            code = codes::LOG_FILTER.as_str(),
            value,
            "RUST_LOG isn't a filter, so the default applies; it takes the form `debug` or `info,gg_gpu=trace`"
        );
    }
}

#[doc(hidden)]
pub use tracing as __tracing;

/// Extracts a reference to [`Error`](crate::Error) through auto-ref and auto-deref.
#[doc(hidden)]
pub trait __AsError {
    fn __as_error(&self) -> &crate::Error;
}

impl __AsError for crate::Error {
    fn __as_error(&self) -> &crate::Error {
        self
    }
}

/// Formats an entity or asset ID as 16 lowercase hex digits, matching `gg_diag::About`.
#[doc(hidden)]
pub struct __HexId(u64);

impl std::fmt::Display for __HexId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

/// An error's code and `About` fields prepared for `tracing::event!`.
#[doc(hidden)]
pub struct __ErrorFields<'a> {
    pub code: &'static str,
    pub entity: Option<tracing::field::DisplayValue<__HexId>>,
    pub asset: Option<tracing::field::DisplayValue<__HexId>>,
    pub path: Option<&'a str>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub component: Option<&'a str>,
    pub field: Option<&'a str>,
}

/// Reads an error's code and optional `About` fields for the error-logging macros.
#[doc(hidden)]
pub fn __error_fields(error: &crate::Error) -> __ErrorFields<'_> {
    let about = error.about();
    __ErrorFields {
        code: error.code().as_str(),
        entity: about
            .and_then(|about| about.entity)
            .map(|id| tracing::field::display(__HexId(id))),
        asset: about
            .and_then(|about| about.asset)
            .map(|id| tracing::field::display(__HexId(id))),
        path: about.and_then(|about| about.path.as_deref()),
        line: about.and_then(|about| about.line),
        column: about.and_then(|about| about.column),
        component: about.and_then(|about| about.component.as_deref()),
        field: about.and_then(|about| about.field.as_deref()),
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __log_error_event {
    (@start $level:expr, $error:expr, $($rest:tt)*) => {
        $crate::__log_error_event!(
            @parse
            $level,
            $error,
            __about,
            [entity = __about.entity,]
            [asset = __about.asset,]
            [path = __about.path,]
            [line = __about.line,]
            [column = __about.column,]
            [component = __about.component,]
            [field = __about.field,],
            [] ;
            $($rest)*
        )
    };
    // Emit with the default `{error:#}` message.
    (
        @parse
        $level:expr,
        $error:expr,
        $about:ident,
        [$($entity:tt)*]
        [$($asset:tt)*]
        [$($path:tt)*]
        [$($line:tt)*]
        [$($column:tt)*]
        [$($component:tt)*]
        [$($field:tt)*],
        [$($extra:tt)*] ;
    ) => {{
        use $crate::log::__AsError as _;
        #[allow(clippy::match_single_binding)]
        match &$error {
            __raw => {
                let __error: &$crate::Error = __raw.__as_error();
                let $about = $crate::log::__error_fields(__error);
                $crate::log::__tracing::event!(
                    $level,
                    code = $about.code,
                    $($entity)*
                    $($asset)*
                    $($path)*
                    $($line)*
                    $($column)*
                    $($component)*
                    $($field)*
                    $($extra)*
                    "{:#}",
                    __error
                );
            }
        }
    }};
    // Emit with a caller-supplied format string and arguments.
    (
        @parse
        $level:expr,
        $error:expr,
        $about:ident,
        [$($entity:tt)*]
        [$($asset:tt)*]
        [$($path:tt)*]
        [$($line:tt)*]
        [$($column:tt)*]
        [$($component:tt)*]
        [$($field:tt)*],
        [$($extra:tt)*] ;
        $fmt:literal $(, $($args:tt)*)?
    ) => {{
        use $crate::log::__AsError as _;
        #[allow(clippy::match_single_binding)]
        match &$error {
            __raw => {
                let __error: &$crate::Error = __raw.__as_error();
                let $about = $crate::log::__error_fields(__error);
                $crate::log::__tracing::event!(
                    $level,
                    code = $about.code,
                    $($entity)*
                    $($asset)*
                    $($path)*
                    $($line)*
                    $($column)*
                    $($component)*
                    $($field)*
                    $($extra)*
                    $fmt $(, $($args)*)?
                );
            }
        }
    }};
    // Parse extra tracing fields (`k = %v`, `k = ?v`, `k = v`, `%k`, `?k`, `k`).
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        $k:ident = % $v:expr $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* $k = %$v,] ; $($($rest)*)?
        )
    };
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        $k:ident = ? $v:expr $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* $k = ?$v,] ; $($($rest)*)?
        )
    };
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        $k:ident = $v:expr $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* $k = $v,] ; $($($rest)*)?
        )
    };
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        % $k:ident $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* %$k,] ; $($($rest)*)?
        )
    };
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        ? $k:ident $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* ?$k,] ; $($($rest)*)?
        )
    };
    (
        @parse $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, [$($extra:tt)*] ;
        $k:ident $(, $($rest:tt)*)?
    ) => {
        $crate::__log_error_event!(
            @clear $k, $level, $error, $about, $e $a $p $l $c $comp $f, [$($extra)* $k,] ; $($($rest)*)?
        )
    };
    // Reject explicit `code` fields so JSON and console logs never emit duplicate codes.
    (@clear code, $($rest:tt)*) => {
        compile_error!("`log_error!`/`log_warn!`/`log_debug!` already sets `code` from the error")
    };
    // Drop any `About` slot overridden by a caller-supplied field of the same name.
    (@clear entity, $level:expr, $error:expr, $about:ident, $_e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, [] $a $p $l $c $comp $f, $extra ; $($rest)*)
    };
    (@clear asset, $level:expr, $error:expr, $about:ident, $e:tt $_a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e [] $p $l $c $comp $f, $extra ; $($rest)*)
    };
    (@clear path, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $_p:tt $l:tt $c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a [] $l $c $comp $f, $extra ; $($rest)*)
    };
    (@clear line, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $_l:tt $c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a $p [] $c $comp $f, $extra ; $($rest)*)
    };
    (@clear column, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $_c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a $p $l [] $comp $f, $extra ; $($rest)*)
    };
    (@clear component, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $_comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a $p $l $c [] $f, $extra ; $($rest)*)
    };
    (@clear field, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $_f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a $p $l $c $comp [], $extra ; $($rest)*)
    };
    (@clear $other:ident, $level:expr, $error:expr, $about:ident, $e:tt $a:tt $p:tt $l:tt $c:tt $comp:tt $f:tt, $extra:tt ; $($rest:tt)*) => {
        $crate::__log_error_event!(@parse $level, $error, $about, $e $a $p $l $c $comp $f, $extra ; $($rest)*)
    };
}

/// Logs an [`Error`](crate::Error) at `ERROR` with its code, `About` fields and cause chain.
///
/// Pass the error alone (by value or reference) to log `{error:#}`, or follow it with extra
/// `tracing` fields and an optional format message (use `{error:#}` so causes stay intact). Unset
/// `About` fields are omitted from both console and JSON logs; caller fields with the same name
/// replace the corresponding `About` field.
///
/// ```
/// use gg_core::{Error, log_error};
///
/// gg_diag::codes! {
///     /// A stand-in code for the example.
///     EXAMPLE_FAILED = "example.failed";
/// }
///
/// let error = Error::new(EXAMPLE_FAILED, "couldn't open file")
///     .with_about(gg_diag::About::default().path("scenes/arena.ron").line(4));
/// log_error!(error);
/// gg_core::log::log_warn!(&error, stage = "load", "{error:#}; kept previous");
/// ```
#[macro_export]
macro_rules! log_error {
    ($error:expr $(, $($rest:tt)*)?) => {
        $crate::__log_error_event!(
            @start
            $crate::log::__tracing::Level::ERROR,
            $error,
            $($($rest)*)?
        )
    };
}

/// Logs an [`Error`](crate::Error) at `WARN` with its code, `About` fields and cause chain.
///
/// Takes the same forms as [`log_error!`].
#[macro_export]
macro_rules! log_warn {
    ($error:expr $(, $($rest:tt)*)?) => {
        $crate::__log_error_event!(
            @start
            $crate::log::__tracing::Level::WARN,
            $error,
            $($($rest)*)?
        )
    };
}

/// Logs an [`Error`](crate::Error) at `DEBUG` with its code, `About` fields and cause chain.
///
/// Takes the same forms as [`log_error!`].
#[macro_export]
macro_rules! log_debug {
    ($error:expr $(, $($rest:tt)*)?) => {
        $crate::__log_error_event!(
            @start
            $crate::log::__tracing::Level::DEBUG,
            $error,
            $($($rest)*)?
        )
    };
}

pub use crate::{log_debug, log_error, log_warn};

/// Converts `duration` to milliseconds, rounded to the microsecond, like events' `ms` fields.
pub fn millis(duration: Duration) -> f64 {
    (duration.as_nanos() as f64 / 1e3).round() / 1e3
}

/// The JSON log's last events, which any thread can [`read`](Self::read) as they come.
///
/// Events are numbered from 0. It keeps at most 10,000 events and 8 MiB of lines, and drops the
/// oldest first. A line over 1 MiB takes a number but isn't kept. A line that isn't JSON, such as
/// the layer's "can't format" message, takes no number. Keeping a line allocates it, and nothing
/// allocates while nothing logs.
pub struct Events {
    ring: Mutex<Ring>,
    /// Wakes the waiting reads at each push.
    pushed: Condvar,
}

/// Kept oldest first. `end` is the next event's number.
struct Ring {
    kept: VecDeque<Kept>,
    bytes: usize,
    end: u64,
}

struct Kept {
    number: u64,
    level: Level,
    line: Arc<str>,
}

/// What [`Events::read`] read.
#[derive(Debug, PartialEq)]
pub struct Read {
    /// One past the last event looked at, of any level. The next read goes on from here.
    pub next: u64,
    /// The next event's number as the read ended.
    pub end: u64,
    /// Events of any level, from the start to `next`, that were dropped or too long to keep.
    pub missed: u64,
    /// The lines read, in order, without line breaks.
    pub lines: Vec<Arc<str>>,
}

thread_local! {
    /// Whether this thread holds an [`Events`]' lock.
    ///
    /// What the thread logs meanwhile, such as a panic there, isn't kept. Keeping it would wait
    /// forever for the lock.
    static HOLDING: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`HOLDING`] until it drops, including when a panic unwinds.
struct Holding;

impl Holding {
    fn new() -> Self {
        HOLDING.set(true);
        Self
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        HOLDING.set(false);
    }
}

impl Events {
    pub const fn new() -> Self {
        Self {
            ring: Mutex::new(Ring {
                kept: VecDeque::new(),
                bytes: 0,
                end: 0,
            }),
            pushed: Condvar::new(),
        }
    }

    /// Keeps `line`, an event's JSON without its line break, at `level`, and wakes waiting reads.
    pub fn push(&self, level: Level, line: &str) {
        if !line.starts_with('{') || HOLDING.get() {
            return;
        }
        // Allocated before locking, so that no read waits for it.
        let line = (line.len() <= MOST_LINE).then(|| Arc::<str>::from(line));
        {
            let _holding = Holding::new();
            let mut ring = self.lock();
            let ring = &mut *ring;
            let number = ring.end;
            ring.end += 1;
            if let Some(line) = line {
                while ring.kept.len() >= MOST_EVENTS || ring.bytes + line.len() > MOST_BYTES {
                    let Some(oldest) = ring.kept.pop_front() else {
                        break;
                    };
                    ring.bytes -= oldest.line.len();
                }
                let bytes = line.len();
                ring.kept.push_back(Kept {
                    number,
                    level,
                    line,
                });
                ring.bytes += bytes;
            }
        }
        self.pushed.notify_all();
    }

    /// Reads kept events at `min` or more severe, waiting up to `wait` for one.
    ///
    /// - With `from`, it reads from `from`. A `from` past the end reads only the events to come.
    /// - Else with `last`, it reads the last `last` events.
    /// - Else it reads all kept events.
    ///
    /// It reads at most `max_bytes` of lines, but at least one line. The next read goes on from
    /// [`Read::next`].
    pub fn read(
        &self,
        from: Option<u64>,
        last: Option<usize>,
        min: Level,
        wait: Duration,
        max_bytes: usize,
    ) -> Read {
        self.read_coded(from, last, min, None, wait, max_bytes)
    }

    /// Reads like [`read`](Self::read), only the events whose `code` field starts with `code`, if
    /// given. `last` then counts only those.
    ///
    /// An event's line is flat JSON, so its code is the text after `"code":"`.
    pub fn read_coded(
        &self,
        from: Option<u64>,
        last: Option<usize>,
        min: Level,
        code: Option<&str>,
        wait: Duration,
        max_bytes: usize,
    ) -> Read {
        // The flattened event comes before tracing's span list. Span codes belong to
        // enclosing scopes. JSON strings escape their quotes, so a message can't match.
        let key = code.map(|code| format!("\"code\":\"{code}"));
        // `tracing`'s levels order the more verbose ones after the less verbose ones.
        let wanted = |kept: &Kept| {
            kept.level <= min
                && key.as_deref().is_none_or(|key| {
                    let line = &*kept.line;
                    line.split_once(r#","spans":["#)
                        .map_or(line, |(event, _)| event)
                        .contains(key)
                })
        };
        let deadline = Instant::now().checked_add(wait);
        let _holding = Holding::new();
        let mut ring = self.lock();
        let oldest = ring.kept.front().map_or(ring.end, |kept| kept.number);
        let start = match (from, last) {
            (Some(from), _) => from.min(ring.end),
            (None, Some(0)) => ring.end,
            (None, Some(last)) => {
                let mut wanted_kept = ring.kept.iter().rev().filter(|kept| wanted(kept));
                wanted_kept.nth(last - 1).map_or(oldest, |kept| kept.number)
            }
            (None, None) => oldest,
        };
        let (mut next, mut looked, mut bytes) = (start, 0, 0);
        let mut lines = Vec::new();
        loop {
            let at = ring.kept.partition_point(|kept| kept.number < next);
            let mut full = false;
            for kept in ring.kept.range(at..) {
                if wanted(kept) {
                    if !lines.is_empty() && bytes + kept.line.len() > max_bytes {
                        full = true;
                        break;
                    }
                    bytes += kept.line.len();
                    lines.push(kept.line.clone());
                }
                looked += 1;
                next = kept.number + 1;
            }
            if full {
                break;
            }
            // Skips the events after the last kept one, because they were too long to keep.
            next = ring.end;
            let left = deadline.map_or(Duration::MAX, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            if !lines.is_empty() || left.is_zero() {
                break;
            }
            // Pushes at other levels wake it too. It can also wake for no reason.
            ring = (self.pushed.wait_timeout(ring, left))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Read {
            next,
            end: ring.end,
            missed: next - start - looked,
            lines,
        }
    }

    /// Locks the ring, even if it's poisoned.
    ///
    /// A [`push`](Self::push) cut short leaves the ring consistent, except for a number taken.
    /// Reads count that number as missed.
    fn lock(&self) -> MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::new()
    }
}

/// The JSON layer's writer. It writes to `events`, and to the file if the file was made.
struct Tee<W = File> {
    file: Option<Mutex<Filed<W>>>,
    events: &'static Events,
}

/// The JSON log's file, the bytes of lines written to it, and the most it takes ([`MOST_FILE`]
/// but in tests).
struct Filed<W = File> {
    file: W,
    written: u64,
    most: u64,
    /// Latched once the file hits `most` or a write fails, so later writes skip the file.
    stopped: bool,
}

impl<W: io::Write> Filed<W> {
    fn new(file: W, most: u64) -> Self {
        Self {
            file,
            written: 0,
            most,
            stopped: false,
        }
    }

    /// Writes `line`, an event's whole line, while the file stays open and within its most.
    ///
    /// Returns a JSON notice (without its trailing newline) to mirror into [`EVENTS`] when the
    /// file transitions to stopped: `log.full` once `line` would pass `most`, or `log.file` on
    /// the first I/O error. Later writes skip the file and return `None`.
    fn write_line(&mut self, line: &[u8]) -> Option<String> {
        if self.stopped {
            return None;
        }
        let next = self.written.saturating_add(line.len() as u64);
        if next <= self.most {
            return match self.file.write_all(line) {
                Ok(()) => {
                    self.written = next;
                    None
                }
                Err(error) => {
                    self.stopped = true;
                    Some(log_file_line(&error))
                }
            };
        }
        self.stopped = true;
        self.written = self.most;
        let full = log_full_line(self.most);
        let mut with_newline = String::with_capacity(full.len() + 1);
        with_newline.push_str(&full);
        with_newline.push('\n');
        match self.file.write_all(with_newline.as_bytes()) {
            Ok(()) => Some(full),
            Err(error) => Some(log_file_line(&error)),
        }
    }
}

/// Formats the current UTC timestamp as `tracing-subscriber`'s JSON layer does.
fn now_timestamp() -> String {
    let mut time = String::new();
    SystemTime
        .format_time(&mut Writer::new(&mut time))
        .expect("a string takes any text");
    time
}

/// Formats a `log.full` JSON event line (without its trailing newline) for `most` bytes.
fn log_full_line(most: u64) -> String {
    let time = now_timestamp();
    format!(
        "{{\"timestamp\":\"{time}\",\"level\":\"WARN\",\"code\":\"{code}\",\"message\":\"The \
         log's file has taken its most, {most} bytes: later events go only to the console and to \
         those kept in memory\",\"target\":\"gg_core::log\"}}",
        code = codes::LOG_FULL.as_str(),
    )
}

/// Formats a `log.file` JSON event line (without its trailing newline) for a write failure.
fn log_file_line(error: &io::Error) -> String {
    let time = now_timestamp();
    let mut escaped = String::new();
    escape_json_str(&mut escaped, &error.to_string());
    format!(
        "{{\"timestamp\":\"{time}\",\"level\":\"WARN\",\"code\":\"{code}\",\"error\":\"{escaped}\",\
         \"message\":\"Can't write the JSON log, so later events go only to the console and to \
         those kept in memory\",\"target\":\"gg_core::log\"}}",
        code = codes::LOG_FILE.as_str(),
    )
}

/// Appends `text` to `out`, escaping characters that aren't valid raw inside a JSON string.
fn escape_json_str(out: &mut String, text: &str) {
    use std::fmt::Write as _;

    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                write!(out, "\\u{:04x}", c as u32).expect("a string takes any text");
            }
            c => out.push(c),
        }
    }
}

struct TeeWriter<'a, W = File> {
    file: Option<&'a Mutex<Filed<W>>>,
    events: &'static Events,
    level: Level,
}

impl<'a, W: io::Write + Send + 'static> MakeWriter<'a> for Tee<W> {
    type Writer = TeeWriter<'a, W>;

    /// Events come through [`make_writer_for`](Self::make_writer_for). What comes through here has
    /// no event's metadata, so it's kept at info.
    fn make_writer(&'a self) -> Self::Writer {
        TeeWriter {
            file: self.file.as_ref(),
            events: self.events,
            level: Level::INFO,
        }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        TeeWriter {
            level: *meta.level(),
            ..self.make_writer()
        }
    }
}

impl<W: io::Write> io::Write for TeeWriter<'_, W> {
    /// Takes all of `buf`, an event's whole line, so that each line is kept whole.
    ///
    /// A file write failure latches the file closed and records one `log.file` event in
    /// [`EVENTS`] instead of returning `Err` to `tracing-subscriber`, which would print to stderr
    /// even when the console is off.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let notice = self.file.and_then(|file| {
            file.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .write_line(buf)
        });
        if let Ok(text) = std::str::from_utf8(buf) {
            self.events
                .push(self.level, text.strip_suffix('\n').unwrap_or(text));
        }
        if let Some(notice) = notice {
            self.events.push(Level::WARN, &notice);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Returns the filter `RUST_LOG`'s value sets, as [`init`] says, or the default and the bad value.
fn filter(rust_log: Option<&str>) -> (Targets, Option<&str>) {
    let engine = if cfg!(debug_assertions) {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    let default = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_targets(ENGINE_CRATES.map(|target| (target, engine)));
    let (targets, bad) = filter_with_default(default, rust_log);
    (targets.with_target(EDIT_RECEIPTS, LevelFilter::INFO), bad)
}

/// Returns the filter `RUST_LOG`'s value sets for [`init_tool`], defaulting to `WARN`.
fn tool_filter(rust_log: Option<&str>) -> (Targets, Option<&str>) {
    filter_with_default(Targets::new().with_default(LevelFilter::WARN), rust_log)
}

/// Merges `rust_log` onto `default`, returning the bad value when `rust_log` doesn't parse.
fn filter_with_default(default: Targets, rust_log: Option<&str>) -> (Targets, Option<&str>) {
    // `Targets` doesn't trim, so ` gg_gpu=trace` would name target ` gg_gpu`. An empty directive
    // from a stray comma would set every target the value doesn't name to errors.
    let value = rust_log.map(|value| {
        let directives: Vec<&str> = (value.split(',').map(str::trim))
            .filter(|directive| !directive.is_empty())
            .collect();
        (value, directives.join(","))
    });
    let (filter, bad) = match value {
        Some((value, trimmed)) if !trimmed.is_empty() => match trimmed.parse::<Targets>() {
            Ok(filter) if filter.default_level().is_some() => (filter, None),
            // A directive replaces any earlier one for its target, so the value's directives go
            // after the default's. `Targets` writes the default in the syntax it parses.
            Ok(_) => {
                let merged = format!("{default},{trimmed}").parse();
                let merged = merged.expect("the default and the value each parse, so both do");
                (merged, None)
            }
            Err(_) => (default, Some(value)),
        },
        _ => (default, None),
    };
    (filter.with_target(PANICS, LevelFilter::ERROR), bad)
}

/// Whether the console gets colors. It never does under `NO_COLOR`. Otherwise it does under
/// `CLICOLOR_FORCE` or on a terminal that takes ANSI escape codes.
fn colors() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if set("NO_COLOR") {
        return false;
    }
    let forced =
        std::env::var_os("CLICOLOR_FORCE").is_some_and(|value| !value.is_empty() && value != "0");
    forced || (io::stderr().is_terminal() && ansi_codes_work())
}

#[cfg(windows)]
fn ansi_codes_work() -> bool {
    // Older Windows consoles print escape codes until told to interpret them.
    nu_ansi_term::enable_ansi_support().is_ok()
}

#[cfg(not(windows))]
fn ansi_codes_work() -> bool {
    true
}

/// The stem of app `name`'s log files: its ASCII letters and digits in lower case, each other
/// character a `-`.
fn stem(name: &str) -> String {
    let stem = name.chars().map(|c| {
        if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        }
    });
    stem.collect()
}

/// Creates `<dir>/<stem>-<UTC time>Z-<process ID>.jsonl` for app `name` ([`stem`]), or returns
/// that path and the error.
///
/// The run holds the file while it lives, so no other run's start removes it ([`prune`]). On Unix
/// it holds a lock, which readers don't take. On Windows a lock would stop readers, so the file is
/// open without `FILE_SHARE_DELETE` instead.
fn create(name: &str, dir: &Path) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
    let mut time = String::new();
    // `2026-10-21T00:16:49.123456Z` becomes `20261021T001649`.
    SystemTime
        .format_time(&mut Writer::new(&mut time))
        .expect("a string takes any text");
    let time: String = time
        .chars()
        .take(19)
        .filter(|&c| c.is_ascii_digit() || c == 'T')
        .collect();
    let stem = stem(name);
    let path = dir.join(format!("{stem}-{time}Z-{}.jsonl", std::process::id()));
    match std::fs::create_dir_all(dir).and_then(|()| create_new(&path)) {
        Ok(file) => {
            // Where the lock can't be taken, as on some network disks, only the minute since its
            // last write spares the file.
            #[cfg(unix)]
            #[expect(
                clippy::let_underscore_must_use,
                reason = "without the lock, the file is spared by its last write only"
            )]
            let _ = file.try_lock();
            Ok((path, file))
        }
        Err(error) => Err((path, error)),
    }
}

/// Creates the file at `path` to read and write, failing if one is there, like
/// [`File::create_new`].
///
/// Readers share reading and writing with it, but no process may remove it while it's open.
#[cfg(windows)]
fn create_new(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    /// Win32's `FILE_SHARE_READ | FILE_SHARE_WRITE`, without `FILE_SHARE_DELETE`.
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(SHARE_READ_WRITE)
        .open(path)
}

/// Creates the file at `path` to read and write, failing if one is there.
#[cfg(not(windows))]
fn create_new(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

/// Removes `dir`'s earlier log files of the app whose files `stem` names, oldest first, past
/// `most` bytes. Returns how many it removed.
///
/// It takes only the names [`create`] gives that app's runs ([`run_named`]), so other apps' files
/// stay. Newest first by last write, it keeps files while their sizes sum within `most`, and the
/// newest at any size. Past them it keeps a file written in the last [`RECENT`], and one a live
/// run holds. A removal that fails waits for the next run's start.
fn prune(dir: &Path, stem: &str, most: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let named = |entry: &std::fs::DirEntry| {
        let name = entry.file_name();
        name.to_str().is_some_and(|name| run_named(name, stem))
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf, u64)> = (entries.flatten())
        .filter(named)
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((meta.modified().ok()?, entry.path(), meta.len()))
        })
        .collect();
    // Newest first; names break ties.
    files.sort_by(|a, b| b.cmp(a));
    let now = std::time::SystemTime::now();
    let (mut sizes, mut removed) = (0_u64, 0);
    for (at, (written, path, len)) in files.into_iter().enumerate() {
        sizes = sizes.saturating_add(len);
        // A file written after now, by a clock set back since, is recent too.
        let recent = (now.duration_since(written).ok()).is_none_or(|age| age < RECENT);
        if at > 0 && sizes > most && !recent && remove_unheld(&path) {
            removed += 1;
        }
    }
    removed
}

/// Removes the log file at `path` unless a live run holds its lock ([`create`]).
///
/// The lock is held through the removal.
#[cfg(unix)]
fn remove_unheld(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    file.try_lock().is_ok() && std::fs::remove_file(path).is_ok()
}

/// Removes the log file at `path`. A live run's open file refuses it ([`create`]).
#[cfg(not(unix))]
fn remove_unheld(path: &Path) -> bool {
    std::fs::remove_file(path).is_ok()
}

/// Whether `name` is a log file's name that [`create`] gives a run of the app whose files `stem`
/// names: `<stem>-<8 digits>T<6 digits>Z-<digits>.jsonl`.
///
/// A stem is in lower case, so the time's `T` and `Z` tell where it ends.
fn run_named(name: &str, stem: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let rest = (name.strip_prefix(stem))
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".jsonl"));
    let Some((time, process)) = rest.and_then(|rest| rest.split_once('-')) else {
        return false;
    };
    let time = time.strip_suffix('Z').and_then(|time| time.split_once('T'));
    time.is_some_and(|(date, clock)| {
        date.len() == 8 && clock.len() == 6 && digits(date) && digits(clock)
    }) && digits(process)
}

/// Logs a panic as an error with its location.
///
/// It logs under [`PANICS`], so that even `off` passes it. It captures the backtrace at any
/// `RUST_BACKTRACE`, because panics are rare and the backtrace explains them. The backtrace
/// resolves as far as the player's machine can (on Windows, without a PDB). The panic's
/// [`frames`] are for the build's kept symbols to resolve.
fn log_panic(info: &PanicHookInfo<'_>) {
    let message = info
        .payload_as_str()
        .unwrap_or("(a panic whose payload isn't a string)");
    let location = info.location().map(tracing::field::display);
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("unnamed");
    let frames = frames::capture();
    let backtrace = Backtrace::force_capture();
    error!(target: PANICS, code = codes::LOG_PANIC.as_str(), location, thread, frames, %backtrace, "{message}");
}

#[cfg(test)]
mod tests {
    use tracing::Level;

    use super::*;

    /// The level the default logs the engine's crates at.
    const ENGINE: Level = if cfg!(debug_assertions) {
        Level::DEBUG
    } else {
        Level::INFO
    };

    #[test]
    fn targets_alone_set_their_levels_and_keep_the_default_for_the_rest() {
        let (targets, bad) = filter(Some("gg_gpu=trace,gg_renderer=warn"));
        assert_eq!(bad, None);
        assert!(targets.would_enable("gg_gpu::device", &Level::TRACE));
        assert!(!targets.would_enable("gg_renderer", &Level::INFO));
        assert!(targets.would_enable("gg_engine", &ENGINE));
        assert!(targets.would_enable("sandbox", &Level::INFO));
        assert!(!targets.would_enable("sandbox", &Level::DEBUG));
        // A stray comma isn't a directive.
        for value in ["gg_gpu=trace,", ",gg_gpu=trace"] {
            let (targets, bad) = filter(Some(value));
            assert_eq!(bad, None, "{value}");
            assert!(targets.would_enable("gg_gpu", &Level::TRACE), "{value}");
            assert!(targets.would_enable("gg_engine", &ENGINE), "{value}");
            assert!(targets.would_enable("sandbox", &Level::INFO), "{value}");
        }
    }

    #[test]
    fn a_level_for_every_target_replaces_the_default() {
        // Spaces around a directive aren't part of it.
        for value in ["info,gg_gpu=debug", "info, gg_gpu=trace"] {
            let (targets, bad) = filter(Some(value));
            assert_eq!(bad, None, "{value}");
            assert!(targets.would_enable("gg_gpu", &Level::DEBUG), "{value}");
            assert!(!targets.would_enable("gg_engine", &Level::DEBUG), "{value}");
            assert!(targets.would_enable("sandbox", &Level::INFO), "{value}");
        }
        let (targets, _) = filter(Some("off"));
        assert!(!targets.would_enable("gg_engine", &Level::ERROR));
        assert!(!targets.would_enable("sandbox", &Level::ERROR));
    }

    #[test]
    fn no_filter_hides_panics_or_edit_receipts() {
        for value in [
            "off",
            "panic=off",
            "gg_gpu=trace",
            "error,panic=off",
            "warn,gg_engine::api::receipts=off",
            "gg_gpu=loud",
        ] {
            let (targets, _) = filter(Some(value));
            assert!(targets.would_enable(PANICS, &Level::ERROR), "{value}");
            assert!(targets.would_enable(EDIT_RECEIPTS, &Level::INFO), "{value}");
        }
    }

    fn line(n: usize) -> String {
        format!("{{\"n\":{n}}}")
    }

    fn lines(read: &Read) -> Vec<&str> {
        read.lines.iter().map(|line| &**line).collect()
    }

    /// Everything `events` keeps from `from`, without waiting.
    fn all_from(events: &Events, from: Option<u64>) -> Read {
        events.read(from, None, Level::TRACE, Duration::ZERO, usize::MAX)
    }

    #[test]
    fn the_oldest_events_go_past_the_most_kept_by_count_and_by_bytes() {
        let events = Events::new();
        for n in 0..MOST_EVENTS + 5 {
            events.push(Level::INFO, &line(n));
        }
        let read = all_from(&events, None);
        assert_eq!(read.lines.len(), MOST_EVENTS);
        assert_eq!(&*read.lines[0], line(5));
        let end = (MOST_EVENTS + 5) as u64;
        assert_eq!((read.next, read.end, read.missed), (end, end, 0));
        let read = all_from(&events, Some(2));
        assert_eq!((read.lines.len(), read.missed), (MOST_EVENTS, 3));

        // Eight of the longest lines kept fill the bytes kept, so a ninth pushes the first out.
        let events = Events::new();
        let long = |n: usize| format!("{{\"n\":{n},\"x\":\"{}\"}}", "x".repeat(MOST_LINE - 14));
        assert_eq!(long(0).len(), MOST_LINE);
        for n in 0..9 {
            events.push(Level::INFO, &long(n));
        }
        let read = all_from(&events, Some(0));
        assert_eq!((read.lines.len(), read.missed, read.next), (8, 1, 9));
        assert_eq!(&*read.lines[0], long(1));
    }

    #[test]
    fn a_read_takes_the_events_at_its_level_from_where_it_says() {
        let events = Events::new();
        let levels = [Level::INFO, Level::WARN, Level::DEBUG, Level::ERROR];
        for (n, level) in levels.into_iter().enumerate() {
            events.push(level, &line(n));
        }
        let at = |from, last, min| events.read(from, last, min, Duration::ZERO, usize::MAX);
        let warned = at(None, None, Level::WARN);
        assert_eq!(lines(&warned), [line(1), line(3)]);
        assert_eq!((warned.next, warned.end, warned.missed), (4, 4, 0));
        assert_eq!(lines(&at(None, Some(1), Level::TRACE)), [line(3)]);
        assert_eq!(
            lines(&at(None, Some(3), Level::INFO)),
            [line(0), line(1), line(3)]
        );
        assert_eq!(lines(&at(None, Some(9), Level::WARN)), [line(1), line(3)]);
        assert_eq!(lines(&at(Some(2), None, Level::TRACE)), [line(2), line(3)]);
        // Neither the last 0 nor a `from` past the end reads what's there.
        for (from, last) in [(None, Some(0)), (Some(9), None)] {
            let read = at(from, last, Level::TRACE);
            assert!(read.lines.is_empty(), "{from:?} {last:?}");
            assert_eq!((read.next, read.missed), (4, 0), "{from:?} {last:?}");
        }
        // A read takes at least one line at any `max_bytes`. The next read goes on from there.
        let first = events.read(None, None, Level::TRACE, Duration::ZERO, 1);
        assert_eq!((lines(&first), first.next), (vec![&*line(0)], 1));
        let rest = events.read(Some(first.next), None, Level::TRACE, Duration::ZERO, 16);
        assert_eq!((lines(&rest), rest.next), (vec![&*line(1), &*line(2)], 3));
    }

    #[test]
    fn a_read_of_a_code_takes_the_events_whose_code_starts_so() {
        let events = Events::new();
        let coded = |n: usize, code: &str| format!("{{\"n\":{n},\"code\":\"{code}\"}}");
        events.push(Level::WARN, &coded(0, "script.error"));
        events.push(Level::WARN, &line(1));
        // A message naming a code holds it escaped, so it isn't the event's code.
        events.push(
            Level::WARN,
            r#"{"n":2,"message":"see \"code\":\"script.error\""}"#,
        );
        events.push(Level::ERROR, &coded(3, "script.unreadable"));
        events.push(Level::WARN, &coded(4, "play.not_kept"));
        events.push(
            Level::WARN,
            r#"{"n":5,"code":"other","spans":[{"code":"script.error"}]}"#,
        );
        let at = |last, code| {
            let read = events.read_coded(None, last, Level::WARN, code, Duration::ZERO, 1 << 20);
            lines(&read)
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
        };
        let scripts = [coded(0, "script.error"), coded(3, "script.unreadable")];
        assert_eq!(at(None, Some("script.")), scripts);
        // `last` counts only the events of the code.
        assert_eq!(
            at(Some(1), Some("script.")),
            [coded(3, "script.unreadable")]
        );
        assert_eq!(at(None, Some("play.not_kept")), [coded(4, "play.not_kept")]);
        assert_eq!(at(None, Some("net.")), Vec::<String>::new());
        assert_eq!(at(None, None).len(), 6);
    }

    #[test]
    fn a_read_waits_for_an_event_at_its_level_or_until_its_time_is_up() {
        let events: &'static Events = Box::leak(Box::default());
        events.push(Level::INFO, &line(0));
        let pusher = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            events.push(Level::DEBUG, &line(1));
            std::thread::sleep(Duration::from_millis(50));
            events.push(Level::ERROR, &line(2));
        });
        let start = Instant::now();
        let read = events.read(
            Some(1),
            None,
            Level::WARN,
            Duration::from_secs(20),
            usize::MAX,
        );
        pusher.join().expect("the pusher didn't panic");
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "woken by the push"
        );
        assert_eq!(lines(&read), [line(2)]);
        assert_eq!((read.next, read.missed), (3, 0));

        let start = Instant::now();
        let read = events.read(Some(3), None, Level::TRACE, Duration::from_millis(50), 1);
        assert!(start.elapsed() >= Duration::from_millis(50));
        assert!(read.lines.is_empty());
        assert_eq!((read.next, read.end), (3, 3));
    }

    #[test]
    fn lines_that_arent_json_or_are_too_long_arent_kept() {
        let events = Events::new();
        events.push(Level::ERROR, "Unable to format the following event");
        assert_eq!(all_from(&events, None).end, 0, "not numbered");
        let long = format!("{{\"x\":\"{}\"}}", "x".repeat(MOST_LINE));
        events.push(Level::ERROR, &long);
        let read = all_from(&events, Some(0));
        assert!(read.lines.is_empty());
        assert_eq!((read.next, read.end, read.missed), (1, 1, 1));
        events.push(Level::INFO, &line(2));
        let read = all_from(&events, Some(0));
        assert_eq!(lines(&read), [line(2)]);
        assert_eq!((read.next, read.missed), (2, 1));
    }

    #[test]
    fn an_event_logged_holding_the_lock_isnt_kept() {
        let events = Events::new();
        {
            let _holding = Holding::new();
            let _ring = events.lock();
            events.push(Level::ERROR, &line(0));
        }
        assert_eq!(all_from(&events, None).end, 0);
        events.push(Level::ERROR, &line(1));
        assert_eq!(lines(&all_from(&events, None)), [line(1)]);
    }

    /// The log's file takes lines up to its most, then a `log.full` line, then none. The events kept
    /// in memory keep both the events and the `log.full` notice.
    #[test]
    fn the_log_s_file_takes_lines_up_to_its_most_then_says_it_is_full() {
        use std::io::Write as _;

        let path = std::env::temp_dir().join(format!("gg-log-full-{}.jsonl", std::process::id()));
        let file = File::create(&path).expect("a file");
        let events: &'static Events = Box::leak(Box::default());
        let tee = Tee {
            file: Some(Mutex::new(Filed::new(file, 100))),
            events,
        };
        // 40 bytes each, so two fit and a third doesn't.
        let line = |n: usize| format!("{{\"n\":{n},\"x\":\"{}\"}}\n", "x".repeat(25));
        assert_eq!(line(0).len(), 40);
        for n in 0..4 {
            tee.make_writer()
                .write_all(line(n).as_bytes())
                .expect("written");
        }
        let text = std::fs::read_to_string(&path).expect("the file");
        let _ = std::fs::remove_file(&path);
        let written: Vec<&str> = text.lines().collect();
        assert_eq!(written.len(), 3, "{text}");
        assert_eq!(written[..2], [line(0).trim_end(), line(1).trim_end()]);
        assert!(
            written[2].contains("\"code\":\"log.full\""),
            "{}",
            written[2]
        );
        let kept = all_from(events, None);
        assert_eq!(kept.lines.len(), 5, "4 events plus log.full kept in memory");
        let full = events.read_coded(
            None,
            None,
            Level::WARN,
            Some(codes::LOG_FULL.as_str()),
            Duration::ZERO,
            usize::MAX,
        );
        assert_eq!(lines(&full), [written[2]]);
    }

    /// A failing file write latches the file closed, records one `log.file` event in memory, and
    /// keeps later writes succeeding to memory without bubbling `Err` up to `tracing-subscriber`.
    #[test]
    fn a_file_write_error_latches_closed_and_records_one_log_file_event() {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FailingWriter {
            allow: usize,
            attempts: Arc<AtomicUsize>,
        }

        impl io::Write for FailingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                let n = self.attempts.fetch_add(1, Ordering::Relaxed);
                if n < self.allow {
                    Ok(buf.len())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::StorageFull,
                        "disk full on \"/logs\"\nretry",
                    ))
                }
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let attempts = Arc::new(AtomicUsize::new(0));
        let events: &'static Events = Box::leak(Box::default());
        let tee = Tee {
            file: Some(Mutex::new(Filed::new(
                FailingWriter {
                    allow: 1,
                    attempts: Arc::clone(&attempts),
                },
                MOST_FILE,
            ))),
            events,
        };
        let layer = tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_writer(tee);
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            info!("first event");
            info!("second event");
            info!("third event");
            info!("fourth event");
        });
        assert_eq!(
            attempts.load(Ordering::Relaxed),
            2,
            "latched after the first failure"
        );
        let kept = all_from(events, None);
        assert_eq!(kept.lines.len(), 5, "4 events plus one log.file notice");
        let notices = events.read_coded(
            None,
            None,
            Level::WARN,
            Some(codes::LOG_FILE.as_str()),
            Duration::ZERO,
            usize::MAX,
        );
        assert_eq!(notices.lines.len(), 1, "only one log.file notice");
        let notice = &*notices.lines[0];
        assert!(
            notice.contains(r#""error":"disk full on \"/logs\"\nretry""#),
            "error escaped as JSON: {notice}"
        );
        assert!(
            kept.lines.iter().any(|l| l.contains("fourth event")),
            "events after failure still reach memory"
        );
        // Direct TeeWriter writes also return Ok on failure and after latching.
        let direct_attempts = Arc::new(AtomicUsize::new(0));
        let direct_events: &'static Events = Box::leak(Box::default());
        let direct_tee = Tee {
            file: Some(Mutex::new(Filed::new(
                FailingWriter {
                    allow: 0,
                    attempts: Arc::clone(&direct_attempts),
                },
                MOST_FILE,
            ))),
            events: direct_events,
        };
        direct_tee
            .make_writer()
            .write_all(b"{\"n\":1}\n")
            .expect("failing file write still returns Ok");
        direct_tee
            .make_writer()
            .write_all(b"{\"n\":2}\n")
            .expect("latched file write returns Ok");
        assert_eq!(direct_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(all_from(direct_events, None).lines.len(), 3);
    }

    #[test]
    fn error_logging_macros_preserve_about_fields_omit_none_and_keep_caller_metadata() {
        use std::sync::Mutex;

        use gg_diag::About;

        use crate::Error;

        gg_diag::codes! {
            /// A test error code.
            TEST_FAILED = "test.failed";
        }

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);

        impl Capture {
            fn text(&self) -> String {
                String::from_utf8(self.0.lock().expect("lock").clone()).expect("utf8")
            }
        }

        impl io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("lock").extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl<'a> MakeWriter<'a> for Capture {
            type Writer = Self;

            fn make_writer(&'a self) -> Self::Writer {
                self.clone()
            }
        }

        let json_out = Capture::default();
        let console_out = Capture::default();
        let json_layer = tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_file(true)
            .with_line_number(true)
            .with_writer(json_out.clone());
        let console_layer = tracing_subscriber::fmt::layer()
            .event_format(console::Console::new(Instant::now(), false))
            .fmt_fields(console::SpanFields)
            .with_ansi(false)
            .with_writer(console_out.clone());
        let subscriber = tracing_subscriber::registry()
            .with(json_layer)
            .with(console_layer);

        let full_error = Error::new(TEST_FAILED, "bad field")
            .with_source(io::Error::other("root cause"))
            .with_about(
                About::default()
                    .entity(0x5f3a_9c0e_12b4_7d68)
                    .asset(1)
                    .path("scenes/arena.ron")
                    .line(3)
                    .column(7)
                    .component("Transform")
                    .field("translation.x"),
            );
        let partial_error = Error::new(TEST_FAILED, "missing file")
            .with_about(About::default().path("scenes/missing.ron"));
        let bare_error = Error::new(TEST_FAILED, "plain failure");

        let expected_line = line!() + 2;
        tracing::subscriber::with_default(subscriber, || {
            log_error!(full_error);
            log_warn!(
                &partial_error,
                stage = "load",
                "{partial_error:#}; kept old"
            );
            let override_path = "override.ron";
            log_warn!(partial_error, path = override_path);
            let extra = "detail";
            log_debug!(bare_error, extra);
            log_error!(Error::new(TEST_FAILED, "temporary"));
            let disp = "display val";
            let dbg = [1_u32, 2];
            log_warn!(
                bare_error,
                path = %Path::new("a b.ron").display(),
                %disp,
                ?dbg,
                "failed on {}: {bare_error:#}",
                "item"
            );
        });

        let json_text = json_out.text();
        let json_lines: Vec<&str> = json_text.lines().collect();
        assert_eq!(json_lines.len(), 6, "{json_text}");

        // 1. Full error: all 7 About fields, cause chain, and caller file/line/target.
        let first = json_lines[0];
        assert!(first.contains(r#""level":"ERROR""#), "{first}");
        assert!(first.contains(r#""code":"test.failed""#), "{first}");
        assert!(first.contains(r#""entity":"5f3a9c0e12b47d68""#), "{first}");
        assert!(first.contains(r#""asset":"0000000000000001""#), "{first}");
        assert!(first.contains(r#""path":"scenes/arena.ron""#), "{first}");
        assert!(first.contains(r#""line":3"#), "{first}");
        assert!(first.contains(r#""column":7"#), "{first}");
        assert!(first.contains(r#""component":"Transform""#), "{first}");
        assert!(first.contains(r#""field":"translation.x""#), "{first}");
        assert!(
            first.contains(r#""message":"bad field: root cause""#),
            "{first}"
        );
        assert!(
            first.contains(r#""target":"gg_core::log::tests""#),
            "{first}"
        );
        assert!(
            first.contains(&format!(r#""line_number":{expected_line}"#)),
            "{first}"
        );
        assert!(first.contains("log.rs"), "{first}");

        // 2. Partial error: unset About fields are omitted (no null/empty keys).
        let second = json_lines[1];
        assert!(second.contains(r#""level":"WARN""#), "{second}");
        assert!(
            second.contains(r#""path":"scenes/missing.ron""#),
            "{second}"
        );
        assert!(second.contains(r#""stage":"load""#), "{second}");
        assert!(
            second.contains(r#""message":"missing file; kept old""#),
            "{second}"
        );
        for absent in ["entity", "asset", "line", "column", "component", "field"] {
            assert!(
                !second.contains(&format!(r#""{absent}":"#)),
                "unset field `{absent}` leaked into JSON: {second}"
            );
        }

        // 3. Explicit caller field replaces the matching About field with no duplicate.
        let third = json_lines[2];
        assert!(third.contains(r#""path":"override.ron""#), "{third}");
        assert!(!third.contains("scenes/missing.ron"), "{third}");

        // 4. Bare error at DEBUG with shorthand extra field: none of About emitted.
        let fourth = json_lines[3];
        assert!(fourth.contains(r#""level":"DEBUG""#), "{fourth}");
        assert!(fourth.contains(r#""extra":"detail""#), "{fourth}");
        assert!(!fourth.contains("null"), "{fourth}");

        // 5. Temporary Error expression compiles and logs cleanly.
        let fifth = json_lines[4];
        assert!(fifth.contains(r#""message":"temporary""#), "{fifth}");

        // 6. Display/debug extra fields and positional format args.
        let sixth = json_lines[5];
        assert!(sixth.contains(r#""path":"a b.ron""#), "{sixth}");
        assert!(sixth.contains(r#""disp":"display val""#), "{sixth}");
        assert!(sixth.contains(r#""dbg":"[1, 2]""#), "{sixth}");
        assert!(
            sixth.contains(r#""message":"failed on item: plain failure""#),
            "{sixth}"
        );

        let console_text = console_out.text();
        let console_lines: Vec<&str> = console_text.lines().collect();
        assert_eq!(console_lines.len(), 6, "{console_text}");
        assert!(
            console_lines[0].contains("entity=5f3a9c0e12b47d68"),
            "{}",
            console_lines[0]
        );
        assert!(
            console_lines[0].contains("bad field: root cause"),
            "{}",
            console_lines[0]
        );
        assert_eq!(
            console_lines[2].matches("path=").count(),
            1,
            "no duplicate path field on console: {}",
            console_lines[2]
        );
        assert!(
            console_lines[5].contains(r#"path="a b.ron" disp="display val" dbg="[1, 2]""#),
            "extra display/debug fields quoted on console: {}",
            console_lines[5]
        );
        for absent in [
            "entity=",
            "asset=",
            "line=",
            "column=",
            "component=",
            "field=",
        ] {
            assert!(
                !console_lines[1].contains(absent),
                "unset `{absent}` leaked on console: {}",
                console_lines[1]
            );
        }
    }

    #[test]
    fn tool_filter_defaults_to_warn_and_honors_rust_log() {
        for value in [None, Some(" "), Some("cook=loud")] {
            let (targets, bad) = tool_filter(value);
            assert_eq!(bad, value.filter(|value| !value.trim().is_empty()));
            assert!(targets.would_enable("cook", &Level::WARN), "{value:?}");
            assert!(targets.would_enable("gg_engine", &Level::WARN), "{value:?}");
            assert!(!targets.would_enable("cook", &Level::INFO), "{value:?}");
            assert!(
                !targets.would_enable("gg_engine", &Level::INFO),
                "{value:?}"
            );
            assert!(!targets.would_enable("gg_gpu", &Level::DEBUG), "{value:?}");
        }
        let (targets, bad) = tool_filter(Some("cook=debug"));
        assert_eq!(bad, None);
        assert!(targets.would_enable("cook", &Level::DEBUG));
        assert!(targets.would_enable("gg_engine", &Level::WARN));
        assert!(!targets.would_enable("gg_engine", &Level::INFO));

        let (targets, bad) = tool_filter(Some("info"));
        assert_eq!(bad, None);
        assert!(targets.would_enable("cook", &Level::INFO));
        assert!(targets.would_enable("gg_engine", &Level::INFO));
    }

    /// A run's start removes its app's earlier files past the most kept, oldest first.
    ///
    /// It keeps the newest at any size, and files written in the last minute or held by a live
    /// run. Other apps' files, and files not named as a run's, stay.
    #[test]
    fn a_run_s_start_removes_its_app_s_oldest_files_past_the_most_kept() {
        let dir = std::env::temp_dir().join(format!("gg-log-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory");
        let now = std::time::SystemTime::now();
        let ago = |seconds: u64| now - Duration::from_secs(seconds);
        // A file of `len` bytes, last written at `at`.
        let made = |name: &str, len: u64, at: std::time::SystemTime| {
            let path = dir.join(name);
            let file = File::create(&path).expect("a file");
            file.set_len(len).expect("sized");
            file.set_modified(at).expect("dated");
            path
        };
        // Newest first, the first two fit in the 100 bytes kept, and the rest are past them.
        let newest = made("tested-20261201T000500Z-15.jsonl", 60, ago(120));
        let fits = made("tested-20261201T000400Z-14.jsonl", 40, ago(180));
        let past = made("tested-20261201T000300Z-13.jsonl", 1, ago(240));
        let oldest = made("tested-20261201T000100Z-11.jsonl", 50, ago(600));
        let others = [
            "testedx-20261201T000000Z-10.jsonl",
            "other-20261201T000000Z-10.jsonl",
            "tested-notes.jsonl",
            "tested-20261201T000000Z-10.json",
            "tested-2026120T000000Z-10.jsonl",
            "tested-20261201T000000Z-.jsonl",
            "tested-20261201t000000z-10.jsonl",
        ];
        let others = others.map(|name| made(name, 500, ago(3600)));
        prune(&dir, "tested", 100);
        let there = |paths: &[&PathBuf]| paths.iter().map(|path| path.exists()).collect::<Vec<_>>();
        let kept = there(&[&newest, &fits, &past, &oldest]);
        assert_eq!(kept, [true, true, false, false]);
        let stayed = others.iter().all(|path| path.exists());
        assert!(stayed, "others' files stay");
        // A newest file past the most alone, a recent one, and one a live run holds.
        let (held, file) = create("Tested", &dir).expect("created");
        file.set_len(10).expect("sized");
        file.set_modified(ago(1800)).expect("dated");
        let large = made("tested-20261201T000700Z-17.jsonl", 150, ago(10));
        let recent = made("tested-20261201T000600Z-16.jsonl", 10, ago(30));
        prune(&dir, "tested", 100);
        let kept = there(&[&large, &recent, &newest, &fits, &held]);
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(kept, [true, true, false, false, true]);
    }

    #[test]
    fn without_a_filter_the_default_applies() {
        for value in [None, Some(" "), Some("gg_gpu=loud")] {
            let (targets, bad) = filter(value);
            assert_eq!(bad, value.filter(|value| !value.trim().is_empty()));
            assert!(targets.would_enable("gg_gpu", &ENGINE), "{value:?}");
            assert!(targets.would_enable("gg_relay", &ENGINE), "{value:?}");
            assert!(!targets.would_enable("gg_gpu", &Level::TRACE), "{value:?}");
            assert!(targets.would_enable("sandbox", &Level::INFO), "{value:?}");
            assert!(!targets.would_enable("sandbox", &Level::DEBUG), "{value:?}");
        }
    }
}
