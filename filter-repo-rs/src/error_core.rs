use std::error::Error as StdError;
use std::fmt;
use std::io;

use crate::preflight_error::SanityCheckError;
use filter_repo_core::rewrite_error::{ApplicationError, Stage};

#[derive(Debug)]
struct ApplicationDiagnostic {
    stage: Stage,
    error: io::Error,
}

impl fmt::Display for ApplicationDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl StdError for ApplicationDiagnostic {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.error.source()
    }
}

/// Top-level error type for filter-repo-rs operations.
///
/// This consolidates the different error sources used by the application
/// and preserves the human-friendly formatting already implemented by
/// [`SanityCheckError`].
#[derive(Debug)]
pub enum FilterRepoError {
    /// Wrapper around lower-level I/O failures.
    Io(io::Error),
    /// Rich sanity-check failure reporting.
    Sanity(SanityCheckError),
    /// Invalid option or configuration supplied by the caller.
    InvalidOptions(String),
    /// Failures that occur while running secret detection mode.
    Detect { message: String, source: io::Error },
    /// Early, explicit process exit request (e.g. --help/--version).
    Exit(i32),
}

impl fmt::Display for FilterRepoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FilterRepoError::Io(err) => write!(f, "{err}"),
            FilterRepoError::Sanity(err) => write!(f, "{err}"),
            FilterRepoError::InvalidOptions(msg) => f.write_str(msg),
            FilterRepoError::Detect { message, .. } => f.write_str(message),
            FilterRepoError::Exit(_) => Ok(()),
        }
    }
}

impl StdError for FilterRepoError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            FilterRepoError::Io(err) => Some(err),
            FilterRepoError::Sanity(err) => err.source(),
            FilterRepoError::InvalidOptions(_) => None,
            FilterRepoError::Detect { source, .. } => Some(source),
            FilterRepoError::Exit(_) => None,
        }
    }
}

impl From<ApplicationError> for FilterRepoError {
    fn from(err: ApplicationError) -> Self {
        Self::from_application(err, ApplicationError::into_compat_io)
    }
}

impl From<io::Error> for FilterRepoError {
    fn from(err: io::Error) -> Self {
        FilterRepoError::Io(err)
    }
}

impl From<SanityCheckError> for FilterRepoError {
    fn from(err: SanityCheckError) -> Self {
        FilterRepoError::Sanity(err)
    }
}

impl From<FilterRepoError> for io::Error {
    fn from(err: FilterRepoError) -> Self {
        match err {
            FilterRepoError::Io(inner) => inner,
            other => io::Error::other(other),
        }
    }
}

impl FilterRepoError {
    /// Convenience constructor for invalid option failures.
    pub fn invalid_options(msg: impl Into<String>) -> Self {
        FilterRepoError::InvalidOptions(msg.into())
    }

    pub fn detect(msg: impl Into<String>, source: io::Error) -> Self {
        FilterRepoError::Detect {
            message: msg.into(),
            source,
        }
    }

    pub fn exit(code: i32) -> Self {
        FilterRepoError::Exit(code)
    }

    // A recovery notice may add text to the diagnostic. Capture the stage
    // before that conversion consumes the original error.
    pub(crate) fn from_application(
        err: ApplicationError,
        diagnostic: impl FnOnce(ApplicationError) -> io::Error,
    ) -> Self {
        let stage = err.compatibility_stage();
        let error = diagnostic(err);
        match stage {
            Some(stage) => Self::Io(io::Error::new(
                error.kind(),
                ApplicationDiagnostic { stage, error },
            )),
            None => Self::Io(error),
        }
    }

    /// The failing rewrite operation, when available. Transparent raw OS
    /// errors keep their numeric code instead of gaining a wrapper.
    pub fn application_stage(&self) -> Option<Stage> {
        let FilterRepoError::Io(error) = self else {
            return None;
        };
        error
            .get_ref()
            .and_then(|source| source.downcast_ref::<ApplicationDiagnostic>())
            .map(|diagnostic| diagnostic.stage)
    }
}

/// Convenience result alias using [`FilterRepoError`].
pub type Result<T> = std::result::Result<T, FilterRepoError>;

#[cfg(test)]
mod tests {
    use super::*;
    use filter_repo_core::rewrite_error::{AtStage, Stage};

    #[test]
    fn typed_failure_keeps_its_cause_and_the_public_io_diagnostic() {
        let failed = || Err::<(), _>(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        let err = failed().at(Stage::WriteMaps).unwrap_err();
        let source = err.source().unwrap().source().unwrap();
        assert_eq!(
            source.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        let public = FilterRepoError::from(err);
        let FilterRepoError::Io(ref inner) = public else {
            panic!("expected public I/O failure")
        };
        assert_eq!(inner.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(inner.to_string(), "writing rewrite maps failed: denied");
        assert!(inner.source().is_none());
        assert_eq!(public.application_stage(), Some(Stage::WriteMaps));

        let os_error = io::Error::from_raw_os_error(2);
        let err = Err::<(), _>(os_error).at(Stage::OpenSession).unwrap_err();
        let public = FilterRepoError::from(err);
        let FilterRepoError::Io(ref inner) = public else {
            panic!("expected transparent I/O failure")
        };
        assert_eq!(inner.raw_os_error(), Some(2));
        assert_eq!(public.application_stage(), None);
    }

    #[test]
    fn storage_failures_keep_their_kind_through_the_publication_notice() {
        for stage in [
            Stage::WriteMaps,
            Stage::Report,
            Stage::Cleanup,
            Stage::FinishSession,
        ] {
            let cause = Err::<(), _>(io::Error::from(io::ErrorKind::StorageFull))
                .at(stage)
                .unwrap_err();
            let public = FilterRepoError::from(ApplicationError::Partial(Box::new(cause)));
            assert_eq!(public.application_stage(), Some(stage));
            assert!(
                matches!(public, FilterRepoError::Io(ref e) if e.kind() == io::ErrorKind::StorageFull)
            );
        }
        #[cfg(unix)]
        {
            let err = Err::<(), _>(io::Error::from_raw_os_error(28))
                .at(Stage::Backup)
                .unwrap_err();
            assert!(
                matches!(FilterRepoError::from(err), FilterRepoError::Io(ref e) if e.raw_os_error() == Some(28))
            );
        }
    }

    #[test]
    fn partial_failure_retains_its_stage_when_recovery_adds_a_notice() {
        let os_error = io::Error::from_raw_os_error(2);
        let cause = Err::<(), _>(os_error).at(Stage::Cleanup).unwrap_err();
        let failure = ApplicationError::Partial(Box::new(cause));
        let public = FilterRepoError::from_application(failure, |error| {
            io::Error::new(error.kind(), format!("{error}\nInspect recovery.json"))
        });
        assert_eq!(public.application_stage(), Some(Stage::Cleanup));
        assert!(public.to_string().ends_with("Inspect recovery.json"));
        assert_eq!(public.to_string().matches("partially rewritten").count(), 1);
    }
}
