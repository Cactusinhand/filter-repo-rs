use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;

use filter_repo_core::object_id::ObjectFormat;

pub(crate) mod diagnostic;

pub(crate) fn stage_error(stage: &str, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{stage} failed: {err}"))
}

/// Windows canonicalization produces verbatim paths. Git parses these
/// differently from the OS, especially in config includes and bundle names.
/// Only translate paths at the Git boundary, after filesystem checks.
pub(crate) fn git_path(path: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    {
        let path = path.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid Windows path for Git")
        })?;
        windows_git_path(path).map(PathBuf::from)
    }
    #[cfg(not(windows))]
    Ok(path.to_owned())
}

#[cfg(any(windows, test))]
fn windows_git_path(path: &str) -> io::Result<String> {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return Ok(format!("//{}", share.replace('\\', "/")));
    }
    let path = match path.strip_prefix(r"\\?\") {
        Some(drive)
            if matches!(
                drive.as_bytes(),
                [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]
            ) =>
        {
            drive
        }
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported Windows device path for Git",
            ))
        }
        None => path,
    };
    Ok(path.replace('\\', "/"))
}

/// `Child` doesn't reap on drop. Attach this guard before any fallible pipe
/// setup so even an error starting the next command can't leave a child behind.
pub(crate) struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    pub(crate) fn new(child: Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    pub(crate) fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Run a required repository operation without echoing Git's output.
pub(crate) fn run_required(command: &mut Command, stage: &str) -> io::Result<()> {
    // In particular, reset --hard normally prints the new commit subject.
    let (status, cause) =
        write_status(command.stdout(Stdio::null())).map_err(|e| stage_error(stage, e))?;
    if !status.success() {
        return Err(cause.failure(stage, status));
    }
    Ok(())
}

/// For noninteractive Git writes with stdout directed to a file or null.
pub(crate) fn write_status(command: &mut Command) -> io::Result<(ExitStatus, diagnostic::Cause)> {
    let mut child = ChildGuard::new(diagnostic::capture(command).spawn()?);
    drop(child.child_mut().stdin.take());
    let reader = child
        .child_mut()
        .stderr
        .take()
        .map(diagnostic::Reader::start)
        .transpose()?;
    let status = child.wait()?;
    let cause = reader
        .filter(|_| !status.success())
        .map(diagnostic::Reader::cause)
        .unwrap_or_default();
    Ok((status, cause))
}

/// Default timeout for git commands (5 minutes).
pub const DEFAULT_GIT_TIMEOUT_SECS: u64 = 300;

/// Run a git command with timeout.
///
/// Returns error if command times out or fails.
/// The timeout prevents indefinite hangs on problematic repositories.
pub fn run_git_with_timeout(
    repo: Option<&Path>,
    args: &[&str],
    timeout_secs: u64,
) -> io::Result<std::process::Output> {
    use std::time::{Duration, Instant};

    let mut cmd = Command::new("git");
    if let Some(r) = repo {
        cmd.arg("-C").arg(r);
    }
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("failed to spawn git command: {e}")))?;
    let mut stdout_reader = child.stdout.take().map(spawn_reader);
    let mut stderr_reader = child.stderr.take().map(spawn_reader);

    let start_time = Instant::now();
    let timeout = Duration::from_secs(timeout_secs);

    loop {
        match child.try_wait()? {
            Some(status) => {
                let stdout = join_optional_reader(stdout_reader.take(), "stdout")?;
                let stderr = join_optional_reader(stderr_reader.take(), "stderr")?;
                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            None => {
                if start_time.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = join_optional_reader(stdout_reader.take(), "stdout");
                    let _ = join_optional_reader(stderr_reader.take(), "stderr");
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "git {} timed out after {} seconds",
                            args.join(" "),
                            timeout_secs
                        ),
                    ));
                }
                // Adaptive sleep: short polls early, longer polls after 1s
                let elapsed = start_time.elapsed();
                let sleep_ms = if elapsed < Duration::from_secs(1) {
                    10
                } else {
                    100
                };
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        }
    }
}

/// Spawn a background thread that drains a child stream to completion.
///
/// Reading child stdout/stderr from a dedicated thread prevents pipe
/// backpressure deadlocks while the parent keeps writing to or waiting on the
/// child process.
pub(crate) fn spawn_reader<R>(mut reader: R) -> thread::JoinHandle<io::Result<Vec<u8>>>
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    })
}

/// Join a reader thread spawned by [`spawn_reader`], propagating IO errors and
/// converting a panicked thread into an IO error.
pub(crate) fn join_reader(
    reader: thread::JoinHandle<io::Result<Vec<u8>>>,
    stream_name: &str,
) -> io::Result<Vec<u8>> {
    reader
        .join()
        .map_err(|_| io::Error::other(format!("{stream_name} reader thread panicked")))?
}

/// Join an optional reader thread, returning an empty buffer when the stream
/// was never piped.
pub(crate) fn join_optional_reader(
    reader: Option<thread::JoinHandle<io::Result<Vec<u8>>>>,
    stream_name: &str,
) -> io::Result<Vec<u8>> {
    match reader {
        Some(handle) => join_reader(handle, stream_name),
        None => Ok(Vec::new()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCapabilities {
    pub fast_export_anonymize_map: bool,
    pub fast_export_mark_tags: bool,
    pub fast_export_reencode: bool,
    pub diff_tree_combined_all_paths: bool,
    pub cat_file_batch_command: bool,
}

impl Default for GitCapabilities {
    fn default() -> Self {
        Self {
            fast_export_anonymize_map: true,
            fast_export_mark_tags: true,
            fast_export_reencode: true,
            diff_tree_combined_all_paths: true,
            cat_file_batch_command: true,
        }
    }
}

impl GitCapabilities {
    pub fn from_help_texts(
        fast_export_help: &str,
        diff_tree_help: &str,
        cat_file_help: &str,
    ) -> Self {
        let fast_export_anonymize_map = fast_export_help.contains("--anonymize-map");
        let fast_export_mark_tags = fast_export_help.contains("--mark-tags")
            || fast_export_help.contains("--[no-]mark-tags");
        let fast_export_reencode =
            fast_export_help.contains("--reencode") || fast_export_help.contains("--[no-]reencode");
        let diff_tree_combined_all_paths = diff_tree_help.contains("--combined-all-paths");
        let cat_file_batch_command = cat_file_help.contains("--batch-command");

        Self {
            fast_export_anonymize_map,
            fast_export_mark_tags,
            fast_export_reencode,
            diff_tree_combined_all_paths,
            cat_file_batch_command,
        }
    }
}

fn capture_git_help(args: &[&str]) -> io::Result<String> {
    let output = Command::new("git")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    let status_code = output.status.code();
    if !output.status.success() && status_code != Some(129) {
        return Err(io::Error::other(format!("git {} failed", args.join(" "))));
    }
    let mut buf = output.stdout;
    if !output.stderr.is_empty() {
        buf.extend_from_slice(&output.stderr);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn probe_git_capabilities() -> io::Result<GitCapabilities> {
    let fast_export_help = capture_git_help(&["fast-export", "-h"])?;
    crate::signatures::remember(&fast_export_help);
    let diff_tree_help = capture_git_help(&["diff-tree", "-h"])?;
    let cat_file_help = capture_git_help(&["cat-file", "-h"])?;

    Ok(GitCapabilities::from_help_texts(
        &fast_export_help,
        &diff_tree_help,
        &cat_file_help,
    ))
}

pub(crate) fn require_repository_environment() -> io::Result<()> {
    // A caller's environment can redirect both -C and the private Git repository.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_NAMESPACE",
        "GIT_QUARANTINE_PATH",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
    ] {
        if std::env::var_os(name).is_some() {
            return Err(io::Error::other(format!(
                "unset {name} before accessing a repository"
            )));
        }
    }
    Ok(())
}

/// Resolve Git's answer against the repository, keeping paths relative to
/// the caller when possible. Make file arguments absolute before using -C.
pub fn git_dir(repo: &Path) -> io::Result<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("rev-parse")
        .arg("--git-dir")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git -C {repo:?} rev-parse --git-dir failed: not a git repository or Git cannot access it"
        )));
    }
    // Trim only the record terminator. Spaces and non-UTF-8 bytes can be
    // part of a Unix directory name and must never select a different path.
    let raw = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
    #[cfg(windows)]
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    if raw.is_empty() || raw.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid git --git-dir response",
        ));
    }
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStrExt;
        Path::new(std::ffi::OsStr::from_bytes(raw))
    };
    #[cfg(not(unix))]
    let path = Path::new(
        std::str::from_utf8(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
    );
    let resolved = repo.join(path);
    if !resolved.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a Git directory",
        ));
    }
    Ok(resolved)
}

/// Resolve shared object and ref storage for both ordinary and linked worktrees.
pub(crate) fn common_directory(source: &Path) -> io::Result<PathBuf> {
    let git_dir = git_dir(source)?;
    match std::fs::read(git_dir.join("commondir")) {
        Ok(line) => {
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let relative = std::str::from_utf8(line)
                .map_err(|_| io::Error::other("invalid Git common directory"))?;
            git_dir.join(relative).canonicalize()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => git_dir.canonicalize(),
        Err(e) => Err(e),
    }
}

/// Ask for the storage format, including in an empty target repository.
/// Older Git versions echo an unrecognised rev-parse option verbatim.
pub(crate) fn object_format(repo: &Path) -> io::Result<ObjectFormat> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--show-object-format"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "git could not determine the repository object format",
        ));
    }
    let response = String::from_utf8_lossy(&output.stdout);
    match response.trim_end() {
        "sha1" => Ok(ObjectFormat::Sha1),
        "sha256" => Ok(ObjectFormat::Sha256),
        // Git predating --show-object-format supports only SHA-1.
        "--show-object-format" => Ok(ObjectFormat::Sha1),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported Git object format",
        )),
    }
}

/// Get all references in the repository
///
/// Retrieves all Git references (branches, tags, etc.) and their corresponding
/// object hashes using `git for-each-ref`.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
///
/// # Returns
///
/// Returns a HashMap mapping reference names to their object hashes.
///
/// # Examples
///
/// ```rust,no_run
/// use filter_repo_rs::gitutil;
/// use std::path::Path;
///
/// let refs = gitutil::get_all_refs(Path::new(".")).unwrap();
/// for (refname, hash) in refs {
///     println!("{}: {}", refname, hash);
/// }
/// ```
pub fn get_all_refs(repo_path: &Path) -> io::Result<HashMap<String, String>> {
    let mut refs = HashMap::new();
    for_each_ref(repo_path, |name, oid, _, _| {
        if refs.insert(name.to_owned(), oid.to_owned()).is_some() {
            return Err(io::Error::other(
                "duplicate ref in git for-each-ref response",
            ));
        }
        Ok(())
    })?;
    Ok(refs)
}

/// Require one complete record per ref. Git can skip a broken ref while
/// still returning success. Ref names cannot contain spaces.
pub(crate) fn for_each_ref(
    repo: &Path,
    mut visit: impl FnMut(&str, &str, &str, &str) -> io::Result<()>,
) -> io::Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "for-each-ref",
            "--format=%(refname) %(objectname) %(objecttype) %(symref)",
        ])
        .output()?;
    if !output.status.success()
        || !output.stderr.is_empty()
        || !(output.stdout.is_empty() || output.stdout.ends_with(b"\n"))
    {
        return Err(io::Error::other(
            "git for-each-ref failed or returned incomplete refs",
        ));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "cannot safely process a non-UTF-8 ref name",
        )
    })?;
    for line in text.lines() {
        let mut fields = line.split(' ');
        let (Some(name), Some(oid), Some(kind), Some(sym), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(io::Error::other("invalid git for-each-ref response"));
        };
        if !name.starts_with("refs/")
            || !valid_object_id(oid)
            || !matches!(kind, "commit" | "tag" | "tree" | "blob")
        {
            return Err(io::Error::other("invalid git for-each-ref response"));
        }
        visit(name, oid, kind, sym)?;
    }
    Ok(())
}

/// Check if the repository is bare
///
/// Determines whether the repository is a bare repository (no working directory)
/// using `git rev-parse --is-bare-repository`.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
///
/// # Returns
///
/// Returns `true` if the repository is bare, `false` otherwise.
pub fn is_bare_repository(repo_path: &Path) -> io::Result<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("rev-parse")
        .arg("--is-bare-repository")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git -C {repo_path:?} rev-parse --is-bare-repository failed"
        )));
    }

    let result = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_lowercase();
    match result.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid git --is-bare-repository response",
        )),
    }
}

fn valid_object_id(oid: &str) -> bool {
    ObjectFormat::from_hex(oid.as_bytes()).is_some()
}

/// Get reflog entries for a specific reference
///
/// Retrieves all reflog entries for a given reference using `git reflog show`.
/// Returns an empty vector if the reflog doesn't exist.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
/// * `refname` - Name of the reference (e.g., "HEAD", "refs/heads/main")
///
/// # Returns
///
/// Returns a vector of reflog entry hashes, or empty vector if no reflog exists.
pub fn get_reflog_entries(repo_path: &Path, refname: &str) -> io::Result<Vec<String>> {
    let result = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args(["reflog", "exists", refname])
        .output()?;
    match result.status.code() {
        Some(0) => read_existing_reflog(repo_path, refname),
        Some(1) if result.stderr.is_empty() => Ok(Vec::new()),
        _ => Err(io::Error::other(format!(
            "git reflog exists failed: {}",
            result.status
        ))),
    }
}

/// Preflight has already enumerated this log. A disappearing or unreadable
/// entry cannot establish freshness, even if the public lookup allows absence.
pub(crate) fn read_existing_reflog(repo_path: &Path, refname: &str) -> io::Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .arg("reflog")
        .arg("show")
        .arg("--format=%H")
        .arg(refname)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()?;

    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git reflog show failed: {}",
            output.status
        )));
    }

    let output_str = String::from_utf8_lossy(&output.stdout);
    output_str
        .lines()
        .map(|oid| {
            if valid_object_id(oid) {
                Ok(oid.to_owned())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid git reflog show response",
                ))
            }
        })
        .collect()
}

/// List all reflogs in the repository
///
/// Discovers all reflog files by traversing the `.git/logs/refs` directory.
/// Returns an empty vector if no reflogs exist.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
///
/// # Returns
///
/// Returns a vector of reflog names (e.g., "refs/heads/main", "refs/remotes/origin/main").
pub fn list_all_reflogs(repo_path: &Path) -> io::Result<Vec<String>> {
    let git_dir = git_dir(repo_path)?;
    let logs_dir = git_dir.join("logs").join("refs");

    if !metadata_directory_exists(&logs_dir)? {
        return Ok(Vec::new());
    }

    let mut reflogs = Vec::new();
    collect_reflogs(&logs_dir, "refs", &mut reflogs)?;

    Ok(reflogs)
}

// Missing metadata directories are expected in a new repository. Other
// failures must not be confused with an empty inventory.
fn metadata_directory_exists(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Expected a Git metadata directory at {}", path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Recursively collect reflog names from the logs directory
fn collect_reflogs(dir: &Path, prefix: &str, reflogs: &mut Vec<String>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if entry.file_type()?.is_dir() {
            let new_prefix = format!("{}/{}", prefix, name_str);
            collect_reflogs(&path, &new_prefix, reflogs)?;
        } else {
            let reflog_name = format!("{}/{}", prefix, name_str);
            reflogs.push(reflog_name);
        }
    }

    Ok(())
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn detects_capabilities_from_help_texts() {
        let fast_export_help = "\
usage: git fast-export [<options>] <revision-range>\n\
  --anonymize-map=<file>\n\
  --mark-tags\n\
  --reencode=<mode>\n";
        let diff_tree_help = "usage: git diff-tree [--combined-all-paths]";
        let cat_file_help = "usage: git cat-file [--batch-command]";

        let caps =
            GitCapabilities::from_help_texts(fast_export_help, diff_tree_help, cat_file_help);

        assert!(caps.fast_export_anonymize_map);
        assert!(caps.fast_export_mark_tags);
        assert!(caps.fast_export_reencode);
        assert!(caps.diff_tree_combined_all_paths);
        assert!(caps.cat_file_batch_command);
    }

    #[test]
    fn missing_flags_disable_capabilities() {
        let fast_export_help = "usage: git fast-export";
        let diff_tree_help = "usage: git diff-tree";
        let cat_file_help = "usage: git cat-file";

        let caps =
            GitCapabilities::from_help_texts(fast_export_help, diff_tree_help, cat_file_help);

        assert!(!caps.fast_export_anonymize_map);
        assert!(!caps.fast_export_mark_tags);
        assert!(!caps.fast_export_reencode);
        assert!(!caps.diff_tree_combined_all_paths);
        assert!(!caps.cat_file_batch_command);
    }

    #[test]
    fn recognizes_bracketed_flag_variants() {
        let fast_export_help = "--[no-]mark-tags --[no-]reencode";
        let caps = GitCapabilities::from_help_texts(fast_export_help, "", "");
        assert!(caps.fast_export_mark_tags);
        assert!(caps.fast_export_reencode);
    }
}

/// Get replace references in the repository
///
/// Discovers all Git replace references by traversing the `.git/refs/replace` directory.
/// Replace references are used to replace one object with another in Git's object database.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
///
/// # Returns
///
/// Returns a set of replace reference object IDs, or empty set if none exist.
pub fn get_replace_refs(repo_path: &Path) -> io::Result<HashSet<String>> {
    let git_dir = git_dir(repo_path)?;
    let replace_dir = git_dir.join("refs").join("replace");

    if !metadata_directory_exists(&replace_dir)? {
        return Ok(HashSet::new());
    }

    let mut replace_refs = HashSet::new();
    collect_replace_refs(&replace_dir, &mut replace_refs)?;

    Ok(replace_refs)
}

/// Recursively collect replace reference object IDs
fn collect_replace_refs(dir: &Path, replace_refs: &mut HashSet<String>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if entry.file_type()?.is_dir() {
            collect_replace_refs(&path, replace_refs)?;
        } else {
            let name = entry.file_name();
            let name_str = name.to_string_lossy().to_string();
            replace_refs.insert(name_str);
        }
    }

    Ok(())
}

/// Validate Git directory structure based on repository type
///
/// Ensures that the Git directory structure matches the repository type.
/// For bare repositories, `GIT_DIR` should be `.` (the repository root).
/// For non-bare repositories, `GIT_DIR` should be `.git` for the main worktree,
/// or `.git/worktrees/<name>` for linked worktrees.
///
/// # Arguments
///
/// * `repo_path` - Path to the Git repository
/// * `is_bare` - Whether the repository is bare
///
/// # Returns
///
/// Returns `Ok(())` if structure is valid, or an error describing the problem.
pub fn validate_git_dir_structure(repo_path: &Path, is_bare: bool) -> io::Result<()> {
    let git_dir = git_dir(repo_path)?;
    let git_dir_name = git_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");

    if is_bare {
        // For bare repositories, GIT_DIR should be "."
        if git_dir != repo_path {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Bare repository GIT_DIR should be '.', but found '{}'",
                    git_dir.display()
                ),
            ));
        }
    } else {
        // For non-bare repositories, accept:
        // 1) main worktree: GIT_DIR ending in ".git"
        // 2) linked worktree: .../.git/worktrees/<worktree-name>
        let is_linked_worktree_git_dir = repo_path.join(".git").is_file()
            && git_dir
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                == Some("worktrees");

        if git_dir_name != ".git" && !is_linked_worktree_git_dir {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Non-bare repository GIT_DIR should be '.git' or a linked worktree git dir, but found '{}'",
                    git_dir_name
                ),
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;

    #[test]
    fn canonical_windows_paths_reach_git_as_drive_or_network_paths() {
        for (input, expected) in [
            (r"\\?\C:\my repo\.git\config", "C:/my repo/.git/config"),
            (
                r"\\?\UNC\server\share\备份\pack.bundle",
                "//server/share/备份/pack.bundle",
            ),
            (
                r"\\server\share\.git\objects",
                "//server/share/.git/objects",
            ),
            (r"D:\source\file", "D:/source/file"),
            ("C:/repo", "C:/repo"),
        ] {
            assert_eq!(windows_git_path(input).unwrap(), expected);
        }
        assert!(windows_git_path(r"\\?\Volume{abc}\objects").is_err());
    }

    fn create_test_repo() -> io::Result<TempDir> {
        let temp_dir = TempDir::new()?;

        // Initialize git repository
        let output = Command::new("git")
            .arg("init")
            .current_dir(temp_dir.path())
            .output()?;

        if !output.status.success() {
            return Err(io::Error::other("Failed to initialize test git repository"));
        }

        // Configure git user for commits
        Command::new("git")
            .arg("config")
            .arg("user.name")
            .arg("Test User")
            .current_dir(temp_dir.path())
            .output()?;

        Command::new("git")
            .arg("config")
            .arg("user.email")
            .arg("test@example.com")
            .current_dir(temp_dir.path())
            .output()?;

        Ok(temp_dir)
    }

    fn create_bare_repo() -> io::Result<TempDir> {
        let temp_dir = TempDir::new()?;

        // Initialize bare git repository
        let output = Command::new("git")
            .arg("init")
            .arg("--bare")
            .current_dir(temp_dir.path())
            .output()?;

        if !output.status.success() {
            return Err(io::Error::other(
                "Failed to initialize bare test git repository",
            ));
        }

        Ok(temp_dir)
    }

    fn create_commit(repo_path: &Path) -> io::Result<()> {
        // Create a test file
        fs::write(repo_path.join("test.txt"), "test content")?;

        // Add and commit
        Command::new("git")
            .arg("add")
            .arg("test.txt")
            .current_dir(repo_path)
            .output()?;

        Command::new("git")
            .arg("commit")
            .arg("-m")
            .arg("Test commit")
            .current_dir(repo_path)
            .output()?;

        Ok(())
    }

    #[test]
    fn test_get_all_refs_empty_repo() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let refs = get_all_refs(temp_repo.path())?;

        // Empty repo should have no refs
        assert!(refs.is_empty());

        Ok(())
    }

    #[test]
    fn test_get_all_refs_with_commits() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        create_commit(temp_repo.path())?;

        let refs = get_all_refs(temp_repo.path())?;

        // Should have at least HEAD and refs/heads/master (or main)
        assert!(!refs.is_empty());
        assert!(refs.keys().any(|k| k.contains("refs/heads/")));

        Ok(())
    }

    #[test]
    fn test_is_bare_repository_false() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let is_bare = is_bare_repository(temp_repo.path())?;

        assert!(!is_bare);

        Ok(())
    }

    #[test]
    fn test_is_bare_repository_true() -> io::Result<()> {
        let temp_repo = create_bare_repo()?;

        let is_bare = is_bare_repository(temp_repo.path())?;

        assert!(is_bare);

        Ok(())
    }

    #[test]
    fn test_get_reflog_entries_nonexistent() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let entries = get_reflog_entries(temp_repo.path(), "refs/heads/nonexistent")?;

        // Should return empty vector for nonexistent reflog
        assert!(entries.is_empty());

        Ok(())
    }

    #[test]
    fn test_get_reflog_entries_with_commits() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        create_commit(temp_repo.path())?;

        let entries = get_reflog_entries(temp_repo.path(), "HEAD")?;

        // Should have at least one entry after commit
        assert!(!entries.is_empty());

        Ok(())
    }

    #[test]
    fn test_list_all_reflogs_empty_repo() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let result = list_all_reflogs(temp_repo.path());

        // Should succeed even for empty repo
        assert!(result.is_ok());

        Ok(())
    }

    #[test]
    fn test_list_all_reflogs_with_commits() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        create_commit(temp_repo.path())?;

        let reflogs = list_all_reflogs(temp_repo.path())?;

        // Should have reflogs after commit
        assert!(!reflogs.is_empty());

        Ok(())
    }

    #[test]
    fn test_get_replace_refs_empty() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let replace_refs = get_replace_refs(temp_repo.path())?;

        // Should be empty for normal repo
        assert!(replace_refs.is_empty());

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn run_git_with_timeout_drains_stdout_while_child_is_running() -> io::Result<()> {
        let output = run_git_with_timeout(
            None,
            &[
                "-c",
                "alias.emit-large=!sh -c 'i=0; while [ \"$i\" -lt 80000 ]; do printf \"0123456789abcdef\\n\"; i=$((i + 1)); done'",
                "emit-large",
            ],
            30,
        )?;

        assert!(output.status.success(), "large-output alias should succeed");
        assert!(
            output.stdout.len() > 1024 * 1024,
            "expected large stdout capture, got {} bytes",
            output.stdout.len()
        );

        Ok(())
    }

    #[test]
    fn test_validate_git_dir_structure_non_bare() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        let result = validate_git_dir_structure(temp_repo.path(), false);

        // Should succeed for non-bare repo
        assert!(result.is_ok());

        Ok(())
    }

    #[test]
    fn test_validate_git_dir_structure_non_bare_worktree() -> io::Result<()> {
        let temp_repo = create_test_repo()?;
        create_commit(temp_repo.path())?;

        let worktree_root = TempDir::new()?;
        let worktree_path = worktree_root.path().join("linked-worktree");
        let output = Command::new("git")
            .arg("-C")
            .arg(temp_repo.path())
            .arg("worktree")
            .arg("add")
            .arg("--detach")
            .arg(&worktree_path)
            .arg("HEAD")
            .output()?;

        if !output.status.success() {
            return Err(io::Error::other(format!(
                "Failed to create test worktree. stdout: {}, stderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        let result = validate_git_dir_structure(&worktree_path, false);

        assert!(
            result.is_ok(),
            "Expected linked worktree to be valid non-bare repo, got {:?}",
            result
        );

        Ok(())
    }

    #[test]
    fn test_validate_git_dir_structure_bare() -> io::Result<()> {
        let temp_repo = create_bare_repo()?;

        let result = validate_git_dir_structure(temp_repo.path(), true);

        // Should succeed for bare repo
        assert!(result.is_ok());

        Ok(())
    }

    #[test]
    fn test_validate_git_dir_structure_mismatch() -> io::Result<()> {
        let temp_repo = create_test_repo()?;

        // Try to validate non-bare repo as bare - should fail
        let result = validate_git_dir_structure(temp_repo.path(), true);

        assert!(result.is_err());

        Ok(())
    }
}
