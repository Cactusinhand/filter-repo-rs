//! Reject ambiguous ref renames while every original ref is still intact.
use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::Path;
use std::process::Command;

use caseless::Caseless;
use filter_repo_core::plan::{RefSnapshot, RewritePlan};
use filter_repo_core::ports::RefStore;
use unicode_normalization::UnicodeNormalization;

use crate::git_config::GitConfig;
use crate::git_refs::GitRefs;
use crate::gitutil;

/// Run before backup or remote access. Simulate the branch names created by
/// origin migration for a full run, including when previewing a rename.
pub(crate) fn validate(source: &Path, target: &Path, plan: &RewritePlan) -> io::Result<()> {
    // The post-import checkout can otherwise attach a detached HEAD to an
    // arbitrary branch. A unique local tip may then be lost during cleanup.
    if !plan.safety_policy.dry_run && GitRefs(target).symbolic_head()?.is_none() {
        return Err(io::Error::other(
            "target has a detached HEAD. Create or switch to a branch before rewriting",
        ));
    }
    validate_staged(source, source, target, plan)
}

/// Repeat after importing remote refs into an isolated source. A same-repo
/// fast-forward can legitimately have an ID different from the original.
pub(crate) fn validate_staged(
    source: &Path,
    original: &Path,
    target: &Path,
    plan: &RewritePlan,
) -> io::Result<()> {
    let policy = &plan.ref_policy;
    let same_repo = original == target
        || gitutil::git_dir(original)?.canonicalize()?
            == gitutil::git_dir(target)?.canonicalize()?;
    if original == source
        && same_repo
        && policy.tag_rename.is_none()
        && policy.branch_rename.is_none()
    {
        return Ok(());
    }
    let mut incoming = gitutil::get_all_refs(source)?;
    if !plan.scope.partial {
        let migrated: Vec<_> = incoming
            .iter()
            .filter_map(|(name, oid)| {
                let short = name.strip_prefix("refs/remotes/origin/")?;
                (short != "HEAD").then(|| (format!("refs/heads/{short}"), oid.clone()))
            })
            .collect();
        incoming.retain(|name, _| !name.starts_with("refs/remotes/origin/"));
        for (name, oid) in migrated {
            incoming.entry(name).or_insert(oid);
        }
    }
    let selected = selected_refs(source, &plan.scope.refs)?;
    let existing = if same_repo && original == source {
        Default::default()
    } else {
        gitutil::get_all_refs(target)?
    };
    let fs = NameRules::read(target)?;
    let mut names = namespace(&incoming, &existing, &fs)?;

    for (name, oid) in &incoming {
        if selected.as_ref().is_some_and(|s| !s.contains(name)) {
            continue;
        }
        // A bundle made from a separate source cannot back up the target.
        // Never overwrite or remove a different tip there, even under --force.
        if !same_repo && existing.get(name).is_some_and(|old| old != oid) {
            return Err(conflict(
                "an unrelated target ref would be overwritten or deleted",
            ));
        }
        let Some(output) = policy.rename_ref(name.as_bytes()) else {
            continue;
        };
        let output = std::str::from_utf8(&output).map_err(|_| conflict("invalid destination"))?;
        if output == name {
            continue;
        }
        if !valid_name(output) {
            return Err(conflict("invalid destination"));
        }
        let key = fs.key(output);
        if collides(&names, &key) {
            return Err(conflict(
                "destination already exists or overlaps another ref",
            ));
        }
        names.insert(key);
    }
    Ok(())
}

fn namespace(
    incoming: &RefSnapshot,
    existing: &RefSnapshot,
    fs: &NameRules,
) -> io::Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let all = incoming
        .keys()
        .chain(existing.keys().filter(|name| !incoming.contains_key(*name)));
    for name in all {
        let key = fs.key(name);
        if collides(&names, &key) {
            return Err(conflict("overlapping ref names in the combined namespace"));
        }
        names.insert(key);
    }
    Ok(names)
}

fn conflict(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("ref rename conflict: {reason}"),
    )
}

/// Delegate shorthand, symbolic HEAD and revision ranges to Git. Exclusions
/// are limits on traversal and cannot themselves be renamed.
pub(crate) fn selected_refs(
    repo: &Path,
    revisions: &[String],
) -> io::Result<Option<HashSet<String>>> {
    if revisions == ["--all"] {
        return Ok(None);
    }
    let result = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--revs-only", "--symbolic-full-name"])
        .args(revisions)
        .arg("--")
        .output()?;
    if !result.status.success() || !result.stderr.is_empty() {
        return Err(io::Error::other(
            "ref validation failed: use unambiguous revision names",
        ));
    }
    let output = String::from_utf8(result.stdout).map_err(|_| conflict("invalid revision name"))?;
    let names: HashSet<_> = output
        .lines()
        .filter(|name| name.starts_with("refs/"))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        return Err(io::Error::other(
            "ref validation failed: select a named positive revision",
        ));
    }
    Ok(Some(names))
}

pub(crate) struct NameRules {
    pub(crate) ignore_case: bool,
    pub(crate) precompose: bool,
}

impl NameRules {
    pub(crate) fn read(repo: &Path) -> io::Result<Self> {
        // core.ignorecase can be stale when a repository has moved between
        // volumes. Probe an existing Git name without creating a file during
        // preview. Be conservative if both spellings happen to exist.
        let ignore_case = GitConfig::get_bool_config(repo, "core.ignorecase")?.unwrap_or(false)
            || gitutil::git_dir(repo)?.join("head").try_exists()?;
        Ok(Self {
            ignore_case,
            precompose: cfg!(target_os = "macos")
                || GitConfig::get_bool_config(repo, "core.precomposeunicode")?.unwrap_or(false),
        })
    }

    pub(crate) fn key(&self, name: &str) -> String {
        // Full case folding also handles multi-character aliases (ß / ss)
        // and context-sensitive letters such as Greek final sigma.
        match (self.ignore_case, self.precompose) {
            (true, _) if name.is_ascii() => name.to_ascii_lowercase(),
            (true, true) => name.nfd().default_case_fold().nfd().collect(),
            (true, false) => name.chars().default_case_fold().collect(),
            (false, true) if !name.is_ascii() => name.nfd().collect(),
            _ => name.to_owned(),
        }
    }
}

/// The importer creates output refs before the old names are removed.
/// Check the entire occupied namespace, including refs outside the selection.
fn collides(names: &BTreeSet<String>, name: &str) -> bool {
    if names.contains(name)
        || name
            .match_indices('/')
            .any(|(end, _)| names.contains(&name[..end]))
    {
        return true;
    }
    let prefix = format!("{name}/");
    names
        .range(prefix.clone()..)
        .next()
        .is_some_and(|next| next.starts_with(&prefix))
}

// Full refs are already prefixed with refs/heads/ or refs/tags/. Check the
// remaining git-check-ref-format restrictions without a process per ref.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .bytes()
            .any(|b| b <= b' ' || b == 0x7f || b"~^:?*[\\".contains(&b))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}
