//! The error type the engine's crates return.

use std::borrow::Cow;
use std::fmt;

type Source = Box<dyn std::error::Error + Send + Sync + 'static>;

/// An engine error: a stable code, a message naming what failed, and its cause.
///
/// Tools and agents match on codes, so a code names one kind of failure and keeps its meaning.
/// Codes are dotted names, such as `gpu.device_lost`.
pub struct Error {
    code: &'static str,
    message: Cow<'static, str>,
    source: Option<Source>,
}

/// A result whose error is an [`Error`] unless it names another.
pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// Creates an error of `code` that says `message`.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: Cow::Owned(message.into()),
            source: None,
        }
    }

    /// Creates an error of `code` that says `message`, allocating nothing.
    ///
    /// It's for a failure repeated each frame, such as a set that warned once already.
    pub const fn fixed(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message: Cow::Borrowed(message),
            source: None,
        }
    }

    /// Records the lower-level error that caused this one.
    #[must_use]
    pub fn with_source(mut self, source: impl Into<Source>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// Replaces the message and keeps the code and cause.
    ///
    /// It adds context as the error is passed up.
    #[must_use]
    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Cow::Owned(message.into());
        self
    }

    /// The error's code.
    pub fn code(&self) -> &'static str {
        self.code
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

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {self:#}", self.code)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}
