//! The error type the engine's crates return.

use std::borrow::Cow;
use std::fmt;

use gg_diag::{About, Code};

type Source = Box<dyn std::error::Error + Send + Sync + 'static>;

/// An engine error: a stable code, a message naming what failed, what it's about, and its cause.
///
/// Tools and agents match on codes, so a code names one kind of failure and keeps its meaning.
/// Codes are dotted names, such as `gpu.device_lost`, that a crate's `codes.rs` declares
/// ([`gg_diag::codes!`]).
pub struct Error {
    code: Code,
    message: Cow<'static, str>,
    /// `None` when nothing is known, never an empty [`About`]. Boxed, as most errors have none.
    about: Option<Box<About>>,
    source: Option<Source>,
}

/// A result whose error is an [`Error`] unless it names another.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Creates an error of `code` that says `message`.
    ///
    /// `code` is a [`Code`], or its text while call sites still write codes' text (`Code`'s
    /// `From<&'static str>`).
    pub fn new(code: impl Into<Code>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: Cow::Owned(message.into()),
            about: None,
            source: None,
        }
    }

    /// Creates an error of `code` that says `message`, allocating nothing.
    ///
    /// It's for a failure repeated each frame, such as a set that warned once already.
    pub const fn fixed(code: Code, message: &'static str) -> Self {
        Self {
            code,
            message: Cow::Borrowed(message),
            about: None,
            source: None,
        }
    }

    /// Records the lower-level error that caused this one.
    #[must_use]
    pub fn with_source(mut self, source: impl Into<Source>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Replaces the message and keeps the code, what it's about and the cause.
    ///
    /// It adds context as the error is passed up.
    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Cow::Owned(message.into());
        self
    }

    /// Records what the error is about, in place of what it was about. An empty `about` clears it.
    #[must_use]
    pub fn with_about(mut self, about: About) -> Self {
        self.about = (!about.is_empty()).then(|| Box::new(about));
        self
    }

    /// The error's code.
    pub fn code(&self) -> &'static str {
        self.code.as_str()
    }

    /// What the error is about, if anything is known.
    pub fn about(&self) -> Option<&About> {
        self.about.as_deref()
    }
}

/// `{}` writes the message. `{:#}` writes the message, then each cause in turn after `: `.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if f.alternate() {
            let mut cause = std::error::Error::source(self);
            while let Some(error) = cause {
                write!(f, ": {error}")?;
                cause = error.source();
            }
        }
        Ok(())
    }
}

/// `{:?}` writes `[code] `, then `{:#}`, then what the error is about if anything is known.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {self:#}", self.code)?;
        if let Some(about) = &self.about {
            write!(f, " {about:?}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_keeps_what_it_s_about_as_it_s_passed_up() {
        let about = About::default()
            .entity(0x5f3a_9c0e_12b4_7d68)
            .component("Spin");
        let error = Error::new("ecs.no_component", "no `Spin`").with_about(about.clone());
        let error = error.with_message("can't spin it: no `Spin`");
        assert_eq!(error.code(), "ecs.no_component");
        assert_eq!(error.about(), Some(&about));
        let debug = format!("{error:?}");
        assert!(
            debug.starts_with("[ecs.no_component] can't spin it: no `Spin` About {"),
            "{debug}"
        );
        let cleared = error.with_about(About::default());
        assert_eq!(cleared.about(), None);
        let debug = format!("{cleared:?}");
        assert_eq!(debug, "[ecs.no_component] can't spin it: no `Spin`");
    }
}
