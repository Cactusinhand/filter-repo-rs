use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::SanityCheckError;
use crate::{artifacts, gitutil, Interaction};

#[derive(Debug, PartialEq)]
pub enum AlreadyRanState {
    NotRan,
    RecentRan,
    OldRan { age_hours: u64 },
}

pub struct AlreadyRanChecker {
    pub(super) ran_file: PathBuf,
}

impl AlreadyRanChecker {
    pub fn new(repo_path: &Path) -> io::Result<Self> {
        let git_dir = gitutil::git_dir(repo_path)?;
        let ran_file = git_dir.join("filter-repo").join("already_ran");
        Ok(AlreadyRanChecker { ran_file })
    }

    pub fn check_already_ran(&self) -> io::Result<AlreadyRanState> {
        if let Some(dir) = self.ran_file.parent() {
            artifacts::validate_directory(dir)?;
        }
        artifacts::validate_file(&self.ran_file)?;
        let marker = match fs::read(&self.ran_file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(AlreadyRanState::NotRan),
            Err(e) => return Err(e),
        };
        let timestamp = std::str::from_utf8(&marker)
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid already_ran marker. Expected a Unix timestamp. Python git-filter-repo uses a different marker format. Inspect the previous rewrite or use a fresh clone.",
                )
            })?;
        let current_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| io::Error::other("System time before Unix epoch"))?
            .as_secs();
        let age_seconds = current_time.saturating_sub(timestamp);
        let age_hours = age_seconds / 3600;
        if age_hours < 24 {
            Ok(AlreadyRanState::RecentRan)
        } else {
            Ok(AlreadyRanState::OldRan { age_hours })
        }
    }

    pub fn mark_as_ran(&self) -> io::Result<()> {
        self.pending_marker()?
            .persist(&self.ran_file)
            .map_err(|e| e.error)?;
        Ok(())
    }

    pub(crate) fn mark_if_unchanged(
        &self,
        verify: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let pending = self.pending_marker()?;
        verify()?;
        pending
            .persist_noclobber(&self.ran_file)
            .map_err(|e| e.error)?;
        Ok(())
    }

    fn pending_marker(&self) -> io::Result<tempfile::NamedTempFile> {
        let current_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| io::Error::other("System time before Unix epoch"))?
            .as_secs();
        let parent = self
            .ran_file
            .parent()
            .ok_or_else(|| io::Error::other("missing marker directory"))?;
        artifacts::validate_directory(parent)?;
        artifacts::validate_file(&self.ran_file)?;
        fs::create_dir_all(parent)?;
        let mut pending = tempfile::NamedTempFile::new_in(parent)?;
        write!(pending, "{current_time}")?;
        pending.as_file().sync_all()?;
        Ok(pending)
    }

    pub fn clear_ran_marker(&self) -> io::Result<()> {
        if self.ran_file.exists() {
            fs::remove_file(&self.ran_file)?;
        }
        Ok(())
    }

    pub fn prompt_user_for_old_run(&self, age_hours: u64) -> io::Result<bool> {
        // Never interpret a pipeline's data as permission to rewrite history.
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Ok(false);
        }
        eprintln!(
            "Filter-repo-rs was previously run on this repository {} hours ago.",
            age_hours
        );
        eprintln!("The repository may be in an intermediate state.");
        eprint!("Do you want to continue with the existing state? [y/N]: ");
        io::stderr().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        let response = input.trim().to_lowercase();
        Ok(matches!(response.as_str(), "y" | "yes"))
    }

    pub fn marker_file_exists(&self) -> bool {
        self.ran_file.exists()
    }
}

pub(super) fn check_already_ran_detection(
    repo_path: &Path,
    dry_run: bool,
    interaction: Interaction,
) -> Result<(), SanityCheckError> {
    let checker = AlreadyRanChecker::new(repo_path)?;
    if let AlreadyRanState::OldRan { age_hours } = checker.check_already_ran()? {
        if !dry_run
            && (interaction == Interaction::Silent
                || !checker.prompt_user_for_old_run(age_hours)?)
        {
            return Err(SanityCheckError::AlreadyRan {
                ran_file: checker.ran_file,
                age_hours,
                user_confirmed: false,
            });
        }
    }
    Ok(())
}
