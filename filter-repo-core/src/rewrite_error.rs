//! Internal rewrite failures. Keep the underlying error for callers of the
//! application and add context only at the operation that failed.
use std::error::Error;
use std::{fmt, io};

pub use crate::refs::DomainError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    ValidateRefs,
    Backup,
    Fetch,
    Migrate,
    Prepare,
    MarkSuccess,
    OpenDumps,
    OpenSession,
    Stream,
    FlushOriginal,
    FinishSession,
    FlushFiltered,
    Preview,
    ReadMarks,
    PreparePublication,
    VerifyPublication,
    PublishMarks,
    UpdateRefs,
    UpdateHead,
    WriteMaps,
    Reset,
    Report,
    RemoveOrigin,
    Cleanup,
}

impl Stage {
    // Several operations already supply the complete diagnostic, including
    // the specific Git command or exit status. Avoid a redundant prefix.
    fn context(self) -> Option<&'static str> {
        match self {
            Self::FlushFiltered => Some("flushing debug stream"),
            Self::Preview => Some("writing preview report"),
            Self::ReadMarks => Some("reading target-marks"),
            Self::PreparePublication => Some("preparing rewrite publication"),
            Self::VerifyPublication => Some("verifying published history"),
            Self::PublishMarks => Some("publishing target-marks"),
            Self::UpdateRefs => Some("ref update"),
            Self::UpdateHead => Some("HEAD update"),
            Self::WriteMaps => Some("writing rewrite maps"),
            Self::Report => Some("writing rewrite report"),
            Self::MarkSuccess => Some("writing already_ran"),
            Self::ValidateRefs
            | Self::Backup
            | Self::Fetch
            | Self::Migrate
            | Self::Prepare
            | Self::OpenDumps
            | Self::OpenSession
            | Self::Stream
            | Self::FlushOriginal
            | Self::FinishSession
            | Self::Reset
            | Self::RemoveOrigin
            | Self::Cleanup => None,
        }
    }

    pub fn has_context(self) -> bool {
        self.context().is_some()
    }
}

#[derive(Debug)]
pub struct AdapterError {
    pub stage: Stage,
    source: io::Error,
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(context) = self.stage.context() {
            write!(f, "{context} failed: ")?;
        }
        self.source.fmt(f)
    }
}

impl Error for AdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Debug)]
pub enum ApplicationError {
    Partial(Box<ApplicationError>),
    Domain(DomainError),
    Stream(io::Error),
    Adapter(AdapterError),
}

impl ApplicationError {
    pub(crate) fn partial(cause: Self) -> Self {
        Self::Partial(Box::new(cause))
    }

    // Preserve raw OS errors and their cause chain for transparent failures.
    // Contextual diagnostics already include the cause in their text.
    pub fn into_compat_io(self) -> io::Error {
        match self {
            Self::Stream(source) => source,
            Self::Adapter(AdapterError { stage, source }) if stage.context().is_none() => source,
            other => io::Error::new(other.kind(), other.to_string()),
        }
    }

    pub fn kind(&self) -> io::ErrorKind {
        match self {
            Self::Partial(inner) if inner.kind() == io::ErrorKind::StorageFull => {
                io::ErrorKind::StorageFull
            }
            Self::Partial(_) | Self::Domain(_) => io::ErrorKind::Other,
            Self::Stream(err) => err.kind(),
            Self::Adapter(err) => err.source.kind(),
        }
    }

    /// The failing operation, including after a partial write.
    pub fn stage(&self) -> Option<Stage> {
        match self {
            Self::Partial(inner) => inner.stage(),
            Self::Adapter(error) => Some(error.stage),
            Self::Stream(_) => Some(Stage::Stream),
            Self::Domain(DomainError::MissingCommitMark) => Some(Stage::ReadMarks),
            Self::Domain(_) => Some(Stage::UpdateRefs),
        }
    }

    /// Preserve raw OS codes for transparent adapters. Contextual and partial
    /// errors already have a diagnostic wrapper that can carry the stage.
    pub fn compatibility_stage(&self) -> Option<Stage> {
        match self {
            Self::Adapter(error)
                if !error.stage.has_context() && error.source.raw_os_error().is_some() =>
            {
                None
            }
            Self::Stream(error) if error.raw_os_error().is_some() => None,
            _ => self.stage(),
        }
    }
}

impl fmt::Display for ApplicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Partial(err) => write!(f, "{err}\nThe repository may be partially rewritten. Inspect refs and the working tree before continuing."),
            Self::Domain(err @ DomainError::MissingCommitMark) => {
                write!(f, "target-marks validation failed: {err}")
            }
            Self::Domain(err) => write!(f, "ref update failed: {err}"),
            Self::Stream(err) => err.fmt(f),
            Self::Adapter(err) => err.fmt(f),
        }
    }
}

impl Error for ApplicationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(match self {
            Self::Partial(err) => err.as_ref(),
            Self::Domain(err) => err,
            Self::Stream(err) => err,
            Self::Adapter(err) => err,
        })
    }
}

impl From<DomainError> for ApplicationError {
    fn from(err: DomainError) -> Self {
        Self::Domain(err)
    }
}

pub trait AtStage<T> {
    fn at(self, stage: Stage) -> Result<T, ApplicationError>;
}

impl<T> AtStage<T> for io::Result<T> {
    fn at(self, stage: Stage) -> Result<T, ApplicationError> {
        self.map_err(|source| ApplicationError::Adapter(AdapterError { stage, source }))
    }
}
