//! The console format: one line per event, colored so the message stands out and context recedes.
//!
//! ```text
//!    0.505  INFO  gpu::device     GPU selected  name="NVIDIA GeForce RTX 4090" kind=discrete
//!    0.552 ERROR  gpu::vulkan     [gpu.validation] vkCreateImageView(): ...  vuid=VUID-...
//! ```
//!
//! A line holds the seconds since logging started, the level, the source, the error code, the
//! message, the other fields and the spans. Warnings and errors end with their source line.

use std::fmt::{self, Write as _};
use std::time::Instant;

use nu_ansi_term::{Color, Style};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields};
use tracing_subscriber::registry::LookupSpan;

/// The source column's width, so that messages line up.
const SOURCE_WIDTH: usize = 15;

/// The column where messages start, after the time, level and source.
///
/// Later lines of a message or value start there too.
const MESSAGE_COLUMN: usize = 8 + 8 + SOURCE_WIDTH + 1;

pub(super) struct Console {
    start: Instant,
    colors: bool,
}

impl Console {
    pub(super) fn new(start: Instant, colors: bool) -> Self {
        Self { start, colors }
    }
}

impl<S, N> FormatEvent<S, N> for Console
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut w: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let meta = event.metadata();
        if meta.target() == super::EDIT_RECEIPTS {
            return Ok(());
        }
        let level = *meta.level();
        let s = Styles::new(level, self.colors);

        let time = self.start.elapsed();
        write!(
            w,
            "{}{:>4}.{:03}{}",
            s.dim.prefix(),
            time.as_secs(),
            time.subsec_millis(),
            s.dim.suffix()
        )?;
        write!(
            w,
            "{} {:>5} {} ",
            s.level.prefix(),
            level.as_str(),
            s.level.suffix()
        )?;
        write_source(&mut w, meta.target(), &s)?;

        let mut fields = Fields {
            w: &mut w,
            s: &s,
            pass: Pass::Code,
            first: true,
            result: Ok(()),
        };
        for pass in [Pass::Code, Pass::Message, Pass::Rest] {
            fields.pass = pass;
            event.record(&mut fields);
        }
        fields.result?;

        if let Some(scope) = ctx.event_scope() {
            write!(w, "{}", s.dim.prefix())?;
            let mut separator = "  in ";
            for span in scope.from_root() {
                write!(w, "{separator}{}", Value::Str(span.name()))?;
                separator = " > ";
                let extensions = span.extensions();
                if let Some(fields) = extensions.get::<FormattedFields<N>>()
                    && !fields.is_empty()
                {
                    write!(w, "{{{}}}", Value::Str(fields))?;
                }
            }
            write!(w, "{}", s.dim.suffix())?;
        }
        if level <= Level::WARN
            && let (Some(file), Some(line)) = (meta.file(), meta.line())
        {
            write!(w, "  {}{file}:{line}{}", s.dim.prefix(), s.dim.suffix())?;
        }
        writeln!(w)
    }
}

/// Writes an event's source, padded: `gg_gpu::device::candidate::pick` becomes `gpu::device`.
fn write_source(w: &mut Writer<'_>, target: &str, s: &Styles) -> fmt::Result {
    let mut path = target.split("::");
    let krate = path.next().unwrap_or_default();
    let (krate, style) = match krate.strip_prefix("gg_") {
        Some(engine) => (engine, s.engine),
        None => (krate, s.foreign),
    };
    write!(w, "{}{krate}{}", style.prefix(), style.suffix())?;
    let mut width = krate.len();
    if let Some(module) = path.next() {
        write!(w, "{}::{module}{}", s.dim.prefix(), s.dim.suffix())?;
        width += 2 + module.len();
    }
    write!(w, "{:pad$} ", "", pad = SOURCE_WIDTH.saturating_sub(width))
}

/// An event line's colors, all plain when colors are off.
struct Styles {
    /// The context that recedes: time, modules, field names, spans and source lines.
    dim: Style,
    level: Style,
    code: Style,
    message: Style,
    engine: Style,
    foreign: Style,
    /// Field values, by kind.
    text: Style,
    number: Style,
    boolean: Style,
}

impl Styles {
    fn new(level: Level, colors: bool) -> Self {
        let plain = Style::new();
        if !colors {
            return Self {
                dim: plain,
                level: plain,
                code: plain,
                message: plain,
                engine: plain,
                foreign: plain,
                text: plain,
                number: plain,
                boolean: plain,
            };
        }
        let dim = Color::DarkGray.normal();
        // Errors and warnings get a badge, and their message keeps the badge's color.
        let (badge, message) = match level {
            Level::ERROR => (Color::White.on(Color::Red).bold(), Color::LightRed.bold()),
            Level::WARN => (
                Color::Black.on(Color::Yellow).bold(),
                Color::LightYellow.bold(),
            ),
            Level::INFO => (Color::LightGreen.bold(), plain.bold()),
            Level::DEBUG => (Color::LightBlue.bold(), plain),
            _ => (Color::Purple.normal(), dim),
        };
        // Trace events are the least wanted, so their values recede too.
        let value = |color: Color| {
            if level == Level::TRACE {
                dim
            } else {
                color.normal()
            }
        };
        Self {
            dim,
            level: badge,
            code: if level <= Level::WARN { message } else { dim },
            message,
            engine: Color::Cyan.normal(),
            foreign: Color::Purple.normal(),
            text: value(Color::Green),
            number: value(Color::LightCyan),
            boolean: value(Color::Yellow),
        }
    }
}

#[derive(Clone, Copy)]
enum Pass {
    Code,
    Message,
    Rest,
}

/// Writes an event's fields in three passes: code, message, the rest.
struct Fields<'a, 'w> {
    w: &'a mut Writer<'w>,
    s: &'a Styles,
    pass: Pass,
    first: bool,
    result: fmt::Result,
}

impl Fields<'_, '_> {
    /// Writes `field` if this pass is for it. `style` colors the field when it's among the rest.
    fn write(&mut self, field: &Field, value: Value<'_>, style: Style) {
        if self.result.is_err() {
            return;
        }
        let s = self.s;
        self.result = match (self.pass, field.name()) {
            (Pass::Code, "code") => {
                write!(self.w, "{}[{value}]{} ", s.code.prefix(), s.code.suffix())
            }
            (Pass::Message, "message") => {
                write!(
                    self.w,
                    "{}{value}{}",
                    s.message.prefix(),
                    s.message.suffix()
                )
            }
            // `log.*` fields carry the metadata of events from the `log` crate.
            (Pass::Rest, name)
                if !matches!(name, "code" | "message") && !name.starts_with("log.") =>
            {
                let separator = if std::mem::take(&mut self.first) {
                    "  "
                } else {
                    " "
                };
                let name = name.strip_prefix("r#").unwrap_or(name);
                write!(
                    self.w,
                    "{separator}{}{name}={}{}{}{}",
                    s.dim.prefix(),
                    s.dim.suffix(),
                    style.prefix(),
                    Quoted(value),
                    style.suffix()
                )
            }
            _ => Ok(()),
        };
    }
}

// `%` and `?` values arrive through `record_debug`, so they count as text at any type.
impl Visit for Fields<'_, '_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.write(field, Value::Primitive(&value), self.s.number);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.write(field, Value::Primitive(&value), self.s.number);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.write(field, Value::Primitive(&value), self.s.number);
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.write(field, Value::Primitive(&value), self.s.number);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.write(field, Value::Primitive(&value), self.s.number);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.write(field, Value::Primitive(&value), self.s.boolean);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.write(field, Value::Str(value), self.s.text);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.write(field, Value::Debug(value), self.s.text);
    }
}

/// Formats span fields with the same quoting and control-character escaping as event fields.
pub(super) struct SpanFields;

impl<'writer> FormatFields<'writer> for SpanFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> fmt::Result {
        let mut visitor = SpanVisitor {
            w: &mut writer,
            first: true,
            result: Ok(()),
        };
        fields.record(&mut visitor);
        visitor.result
    }
}

/// Writes a span's fields as space-separated `name=value` pairs through [`Quoted`].
struct SpanVisitor<'a, 'w> {
    w: &'a mut Writer<'w>,
    first: bool,
    result: fmt::Result,
}

impl SpanVisitor<'_, '_> {
    fn write(&mut self, field: &Field, value: Value<'_>) {
        if self.result.is_err() {
            return;
        }
        let separator = if std::mem::take(&mut self.first) {
            ""
        } else {
            " "
        };
        let name = field.name().strip_prefix("r#").unwrap_or(field.name());
        self.result = write!(self.w, "{separator}{name}={}", Quoted(value));
    }
}

impl Visit for SpanVisitor<'_, '_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.write(field, Value::Primitive(&value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.write(field, Value::Str(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.write(field, Value::Debug(value));
    }
}

/// A field's value, with control characters escaped.
///
/// The escapes stop a logged string from moving the cursor or changing colors.
#[derive(Clone, Copy)]
enum Value<'a> {
    Str(&'a str),
    /// A number or bool whose debug text is plain ASCII without spaces, quotes or control chars.
    Primitive(&'a dyn fmt::Debug),
    Debug(&'a dyn fmt::Debug),
}

impl fmt::Display for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut f = Escape(f);
        match self {
            Value::Str(text) => f.write_str(text),
            Value::Primitive(value) | Value::Debug(value) => write!(f, "{value:?}"),
        }
    }
}

/// Whether a field value needs quotes to stay readable and free of raw control characters.
fn needs_quoting(text: &str) -> bool {
    text.is_empty()
        || text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '='))
}

/// Writes `text` quoted and escaped when [`needs_quoting`] says so, or verbatim otherwise.
fn write_quoted(f: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    if needs_quoting(text) {
        write!(f, "{text:?}")
    } else {
        f.write_str(text)
    }
}

/// A value after the message. It's quoted if empty or holding spaces, quotes, `=` or control chars.
struct Quoted<'a>(Value<'a>);

impl fmt::Display for Quoted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Value::Str(text) => write_quoted(f, text),
            Value::Primitive(value) => write!(f, "{value:?}"),
            Value::Debug(value) => {
                let rendered = format!("{value:?}");
                write_quoted(f, &rendered)
            }
        }
    }
}

/// Escapes control characters except tab. Starts each line after a newline at the message column.
struct Escape<'a, 'b>(&'a mut fmt::Formatter<'b>);

impl fmt::Write for Escape<'_, '_> {
    fn write_str(&mut self, mut text: &str) -> fmt::Result {
        while let Some((i, c)) = text
            .char_indices()
            .find(|&(_, c)| c.is_control() && c != '\t')
        {
            self.0.write_str(&text[..i])?;
            if c == '\n' {
                write!(self.0, "\n{:width$}", "", width = MESSAGE_COLUMN)?;
            } else {
                write!(self.0, "{}", c.escape_unicode())?;
            }
            text = &text[i + c.len_utf8()..];
        }
        self.0.write_str(text)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    /// A shared in-memory writer for capturing formatted console lines in tests.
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

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn values_escape_control_characters_and_continue_lines_at_the_message() {
        assert_eq!(
            Value::Str("\u{1b}[31mred\tand\nnext").to_string(),
            format!("\\u{{1b}}[31mred\tand\n{:MESSAGE_COLUMN$}next", "")
        );
        assert_eq!(Quoted(Value::Str("two words")).to_string(), "\"two words\"");
        assert_eq!(Quoted(Value::Str("")).to_string(), "\"\"");
        assert_eq!(Quoted(Value::Str("one")).to_string(), "one");
    }

    #[test]
    fn display_debug_and_special_fields_quote_and_escape_consistently() {
        let spaced = tracing::field::display("dir with space/a.ron");
        let multiline = tracing::field::display("line1\nline2\u{1b}[31m");
        let plain = tracing::field::display("scenes/arena.ron");
        let debug_vec = vec!["a", "b"];
        let number = 42_u64;
        let flag = true;

        assert_eq!(
            Quoted(Value::Debug(&spaced)).to_string(),
            "\"dir with space/a.ron\""
        );
        assert_eq!(
            Quoted(Value::Debug(&multiline)).to_string(),
            "\"line1\\nline2\\u{1b}[31m\""
        );
        assert_eq!(Quoted(Value::Debug(&plain)).to_string(), "scenes/arena.ron");
        assert_eq!(
            Quoted(Value::Debug(&debug_vec)).to_string(),
            "\"[\\\"a\\\", \\\"b\\\"]\""
        );
        assert_eq!(Quoted(Value::Str("a=b")).to_string(), "\"a=b\"");
        assert_eq!(Quoted(Value::Str("a\"b")).to_string(), "\"a\\\"b\"");
        assert_eq!(
            Quoted(Value::Str("\u{1b}[31mred")).to_string(),
            "\"\\u{1b}[31mred\""
        );
        assert_eq!(Quoted(Value::Primitive(&number)).to_string(), "42");
        assert_eq!(Quoted(Value::Primitive(&flag)).to_string(), "true");
    }

    #[test]
    fn console_escapes_and_quotes_event_and_span_fields() {
        let out = Capture::default();
        let layer = tracing_subscriber::fmt::layer()
            .event_format(Console::new(Instant::now(), false))
            .fmt_fields(SpanFields)
            .with_ansi(false)
            .with_writer(out.clone());
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "load",
                path = %"my dir/a.ron",
                raw = "\u{1b}[31mred\nnext",
                count = 3_u64
            );
            let _entered = span.enter();
            let items = vec!["x", "y"];
            tracing::info!(
                disp = %"two words\nmore",
                dbg = ?items,
                eq = "k=v",
                ok = true,
                n = 7,
                "loaded"
            );
        });
        let text = out.text();
        assert!(!text.contains('\u{1b}'), "raw escape leaked: {text:?}");
        assert_eq!(
            text.lines().count(),
            1,
            "fields stayed on one line: {text:?}"
        );
        assert!(
            text.contains(r#"disp="two words\nmore""#),
            "display field quoted: {text}"
        );
        assert!(
            text.contains(r#"dbg="[\"x\", \"y\"]""#),
            "debug field quoted: {text}"
        );
        assert!(text.contains(r#"eq="k=v""#), "equals field quoted: {text}");
        assert!(
            text.contains(" ok=true n=7 "),
            "primitives unquoted: {text}"
        );
        assert!(
            text.contains(r#"in load{path="my dir/a.ron" raw="\u{1b}[31mred\nnext" count=3}"#),
            "span fields quoted and escaped: {text}"
        );
    }

    #[test]
    fn console_still_escapes_default_formatted_span_fields() {
        let out = Capture::default();
        let layer = tracing_subscriber::fmt::layer()
            .event_format(Console::new(Instant::now(), false))
            .with_ansi(false)
            .with_writer(out.clone());
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("load", raw = "\u{1b}[31mred");
            let _entered = span.enter();
            tracing::info!("loaded");
        });
        let text = out.text();
        assert!(!text.contains('\u{1b}'), "raw escape leaked: {text:?}");
        assert!(text.contains(r"\u{1b}[31mred"), "escape shown: {text}");
    }
}
