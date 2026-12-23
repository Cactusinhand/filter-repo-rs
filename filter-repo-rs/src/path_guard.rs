//! Protect local paths before publishing a staged rewrite. All inventories
//! use Git's raw NUL-delimited names rather than quoted, line-oriented paths.
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use filter_repo_core::object_id::ObjectFormat;

use crate::gitutil::{is_bare_repository, join_reader, spawn_reader, ChildGuard};
use crate::ref_guard::NameRules;

fn visit_paths(
    repo: &Path,
    args: &[&str],
    mut visit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut child = ChildGuard::new(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let stderr = spawn_reader(
        child
            .child_mut()
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing path inventory diagnostics"))?,
    );
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("could not read Git path inventory"))?;
    let mut reader = BufReader::new(stdout);
    let mut line = Vec::new();
    while reader.read_until(0, &mut line)? != 0 {
        let Some(path) = line.strip_suffix(b"\0").filter(|p| !p.is_empty()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete Git path inventory",
            ));
        };
        visit(path)?;
        line.clear();
    }
    let status = child.wait()?;
    // ls-files can exit successfully after skipping inaccessible directories.
    // In that case, there is no complete inventory against which to check.
    let diagnostics = join_reader(stderr, "path inventory")?;
    if !status.success() || (args[0] == "ls-files" && !diagnostics.is_empty()) {
        return Err(io::Error::other(format!(
            "git {} failed to inspect paths",
            args[0]
        )));
    }
    Ok(())
}

pub(crate) fn visit_tree(
    repo: &Path,
    oid: &[u8],
    visit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let id = std::str::from_utf8(oid)
        .ok()
        .filter(|s| ObjectFormat::from_hex(s.as_bytes()).is_some())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid commit ID for path inventory",
            )
        })?;
    visit_paths(
        repo,
        &["ls-tree", "--full-tree", "-rz", "--name-only", id],
        visit,
    )
}

/// Read raw paths and object IDs for the first commit after an excluded parent.
pub(crate) fn visit_tree_entries(
    repo: &Path,
    oid: &[u8],
    visit: &mut dyn FnMut(filter_repo_core::ports::ParentEntry<'_>) -> io::Result<()>,
) -> io::Result<()> {
    use filter_repo_core::ports::ParentEntry;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid range parent tree");
    let format = ObjectFormat::from_hex(oid).ok_or_else(invalid)?;
    let id = std::str::from_utf8(oid).map_err(|_| invalid())?;
    visit_paths(repo, &["ls-tree", "--full-tree", "-rz", id], |line| {
        let i = line.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
        let path = &line[i + 1..];
        let mut fields = line[..i].split(|&b| b == b' ');
        let mode = fields.next().ok_or_else(invalid)?;
        let kind = fields.next().ok_or_else(invalid)?;
        let oid = fields.next().ok_or_else(invalid)?;
        if path.is_empty()
            || fields.next().is_some()
            || ObjectFormat::from_hex(oid) != Some(format)
            || !matches!(
                (mode, kind),
                (b"100644" | b"100755" | b"120000", b"blob") | (b"160000", b"commit")
            )
        {
            return Err(invalid());
        }
        visit(ParentEntry { mode, oid, path })
    })
}

impl NameRules {
    fn path_key(&self, path: &[u8]) -> Vec<u8> {
        if self.ignore_case || self.precompose {
            if let Ok(s) = std::str::from_utf8(path) {
                return self.key(s).into_bytes();
            }
            if self.ignore_case {
                return path.to_ascii_lowercase();
            }
        }
        path.to_vec()
    }
}

/// A file is also in the way if it would have to become a directory,
/// or a parent of that file would have to be replaced by a file.
fn overlaps(files: &BTreeSet<Vec<u8>>, path: &[u8]) -> bool {
    if files.contains(path)
        || path
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'/' && files.contains(&path[..i]))
    {
        return true;
    }
    let mut prefix = path.to_vec();
    prefix.push(b'/');
    files
        .range::<[u8], _>((
            std::ops::Bound::Included(prefix.as_slice()),
            std::ops::Bound::Unbounded,
        ))
        .next()
        .is_some_and(|next| next.starts_with(&prefix))
}

/// Resolve even a nonexistent destination *before* creating any directories.
/// A parent symlink in a checked-out tree must not redirect a backup.
pub(crate) fn backup_destination(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let (Some(parent), Some(file)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("missing backup name"));
    };
    let mut resolved = PathBuf::new();
    for component in parent.components() {
        if component == Component::ParentDir {
            // Do not create an unverified missing directory just to traverse it.
            resolved = resolved.canonicalize()?;
            resolved.pop();
            continue;
        }
        resolved.push(component);
        if matches!(component, Component::Prefix(_)) {
            // A Windows drive prefix on its own is not an absolute path.
            continue;
        }
        match resolved.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                // macOS exposes its temporary directories through these
                // system-owned aliases, including std::env::temp_dir().
                #[cfg(target_os = "macos")]
                if resolved == Path::new("/var") || resolved == Path::new("/tmp") {
                    resolved = resolved.canonicalize()?;
                    continue;
                }
                return Err(io::Error::other("refusing a linked backup directory"));
            }
            Ok(meta) if meta.is_dir() => resolved = resolved.canonicalize()?,
            Ok(_) => return Err(io::Error::other("expected a backup directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(resolved.join(file))
}

fn protect_metadata(path: &Path, metadata: &Path, bare: bool) -> io::Result<()> {
    let Ok(relative) = path.strip_prefix(metadata) else {
        return Ok(());
    };
    let under = relative.parent();
    let bundle = relative.extension().is_some_and(|ext| ext == "bundle");
    if bundle && under == Some(Path::new("filter-repo")) {
        return Ok(());
    }
    // A relative path in a bare repository is inside its Git directory.
    // Preserve root-level bundles and user-owned backup folders there.
    if bare {
        const RESERVED: &[&str] = &[
            "refs",
            "objects",
            "logs",
            "info",
            "hooks",
            "branches",
            "worktrees",
            "modules",
            "reftable",
            "filter-repo",
            "shallow",
            "packed-refs",
            "config",
            "config.worktree",
            "head",
            "orig_head",
            "fetch_head",
            "merge_head",
            "index",
            "commondir",
            "gitdir",
            "remotes",
            "rr-cache",
            "description",
            "gc.pid",
            "gc.log",
            "maintenance.log",
        ];
        let first = relative
            .iter()
            .next()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if !first.ends_with(".lock")
            && !first.starts_with('.')
            && !RESERVED.contains(&first.as_str())
        {
            return Ok(());
        }
    }
    Err(io::Error::other(
        "backup destination conflicts with Git metadata",
    ))
}

/// A tracked path may be missing on disk. A bundle written there would not
/// appear in the untracked inventory and even a reset deleting it could pass.
pub(crate) fn protect_backup(target: &Path, resolved: &Path) -> io::Result<()> {
    let bare = is_bare_repository(target)?;
    let dir = crate::gitutil::git_dir(target)?.canonicalize()?;
    protect_metadata(resolved, &dir, bare)?;
    if dir.join("commondir").try_exists()? {
        protect_metadata(resolved, &crate::gitutil::common_directory(target)?, false)?;
    }
    if bare {
        return Ok(());
    }
    let root = worktree_root(target)?;
    let Ok(relative) = resolved.strip_prefix(root) else {
        return Ok(());
    };
    if relative.starts_with(".git") {
        return Ok(());
    }
    let rules = NameRules::read(target)?;
    let path = relative
        .iter()
        .map(|part| part.as_encoded_bytes())
        .collect::<Vec<_>>()
        .join(&b'/');
    let backup = BTreeSet::from([rules.path_key(&path)]);
    visit_paths(
        target,
        &["ls-files", "--cached", "--full-name", "-z", "--", ":/"],
        |path| {
            if overlaps(&backup, &rules.path_key(path)) {
                return Err(io::Error::other(
                    "path conflict: a tracked file would overwrite the backup",
                ));
            }
            Ok(())
        },
    )
}

pub(crate) fn worktree_root(target: &Path) -> io::Result<PathBuf> {
    // --show-cdup is purely relative, so the worktree need not have a UTF-8 name.
    let output = Command::new("git")
        .arg("-C")
        .arg(target)
        .args(["rev-parse", "--show-cdup"])
        .output()?;
    let cdup = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    let relative = cdup.strip_suffix('\n').and_then(|s| {
        let s = s.strip_suffix('\r').unwrap_or(s);
        (s.trim_start_matches("../").is_empty()).then_some(s)
    });
    if !output.status.success() || relative.is_none() {
        return Err(io::Error::other("failed to locate the worktree"));
    }
    target.join(relative.unwrap()).canonicalize()
}

/// Called after the staged HEAD is known but before changing any real ref.
/// Deliberately omit --exclude-standard. Ignored files can be overwritten by
/// reset --hard, and a backup may have appeared since the first preflight.
pub(crate) fn protect_checkout(target: &Path, staged: &Path, head: &str) -> io::Result<()> {
    if is_bare_repository(target)? {
        return Ok(());
    }
    let names = NameRules::read(target)?;
    let mut local = BTreeSet::new();
    visit_paths(
        target,
        &["ls-files", "--others", "--full-name", "-z", "--", ":/"],
        |path| {
            // Git lists untracked nested repositories with a trailing slash.
            local.insert(names.path_key(path.strip_suffix(b"/").unwrap_or(path)));
            Ok(())
        },
    )?;
    // Comparison on the local filesystem may coalesce names that are
    // distinct in the Git tree. Check both kinds of conflict in one pass.
    let normalize = names.ignore_case || names.precompose;
    if local.is_empty() && !normalize {
        return Ok(());
    }
    visit_tree(staged, head.as_bytes(), |path| {
        let key = names.path_key(path);
        if overlaps(&local, &key) {
            return Err(io::Error::other(
                "path conflict: checkout would overwrite another file, ignored path or backup",
            ));
        }
        if normalize {
            local.insert(key);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn backup_uses_the_index_even_for_a_missing_file_and_nested_worktree_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "core.ignorecase", "true"]);
        let dir = root.join("nested");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("old.bundle"), "tracked").unwrap();
        git(root, &["add", "."]);
        std::fs::remove_file(dir.join("old.bundle")).unwrap();
        let check = |dest: &Path| protect_backup(&dir, &backup_destination(dest)?);
        assert!(check(&dir.join("OLD.bundle")).is_err());
        check(&dir.join("other.bundle")).unwrap();
        assert!(check(&root.join(".git/other.bundle")).is_err());
        check(&root.join(".git/filter-repo/other.bundle")).unwrap();
    }

    #[test]
    fn checkout_protects_ignored_files_and_directory_prefixes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "target"]);
        git(root, &["init", "-q", "stage"]);
        let local = root.join("target");
        let stage = root.join("stage");
        std::fs::create_dir(stage.join("out")).unwrap();
        std::fs::write(stage.join("out/saved.bundle"), "rewritten").unwrap();
        git(&stage, &["add", "."]);
        let tree = git(&stage, &["write-tree"]);
        std::fs::write(local.join(".gitignore"), "out\n").unwrap();
        std::fs::write(local.join("out"), "ignored").unwrap();
        assert!(protect_checkout(&local, &stage, &tree).is_err());
        std::fs::remove_file(local.join("out")).unwrap();
        std::fs::create_dir(local.join("out")).unwrap();
        std::fs::write(local.join("out/other"), "unrelated").unwrap();
        protect_checkout(&local, &stage, &tree).unwrap();
        std::fs::write(local.join("out/saved.bundle"), "backup").unwrap();
        assert!(protect_checkout(&local, &stage, &tree).is_err());
        std::fs::remove_file(local.join("out/saved.bundle")).unwrap();
        std::fs::create_dir(local.join("out/saved.bundle")).unwrap();
        std::fs::write(local.join("out/saved.bundle/data"), "nested").unwrap();
        assert!(protect_checkout(&local, &stage, &tree).is_err());
    }

    #[test]
    fn local_name_equivalence_respects_case_folding_and_unicode_normalization() {
        let names = NameRules {
            ignore_case: true,
            precompose: true,
        };
        let files = BTreeSet::from([names.path_key("A/É.txt".as_bytes())]);
        assert!(overlaps(
            &files,
            &names.path_key("a/e\u{301}.txt".as_bytes())
        ));
        assert!(!overlaps(
            &files,
            &names.path_key("a/e\u{301}.txt.bak".as_bytes())
        ));
    }
}
