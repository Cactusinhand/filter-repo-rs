//! Pure ref naming, update validation, and HEAD selection.
use std::borrow::Cow;

use crate::plan::{CommitMap, RefChanges, RefMap, RefPolicy, RefSnapshot, RefUpdates, TargetMarks};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DomainError {
    MissingCommitMark,
    MissingReplacement,
    EmptyResetTarget,
    MissingResetMark,
}

impl std::fmt::Display for DomainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::MissingCommitMark => "missing commit mark",
            Self::MissingReplacement => "ref rename failed: missing replacement ref",
            Self::EmptyResetTarget => "empty ref update target",
            Self::MissingResetMark => "missing target mark for ref update",
        })
    }
}

impl std::error::Error for DomainError {}

pub(crate) enum ResetTarget<'a> {
    Object(Vec<u8>),
    Revision(&'a [u8]),
}

/// Only a named revision needs a repository lookup.
pub(crate) fn reset_target<'a>(
    target: &'a [u8],
    marks: &TargetMarks,
) -> Result<ResetTarget<'a>, DomainError> {
    if target.is_empty() {
        return Err(DomainError::EmptyResetTarget);
    }
    if let Some(mark) = target.strip_prefix(b":") {
        let oid = std::str::from_utf8(mark)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .and_then(|number| marks.get(&number))
            .ok_or(DomainError::MissingResetMark)?;
        return Ok(ResetTarget::Object(oid.to_vec()));
    }
    if matches!(target.len(), 40 | 64) && target.iter().all(u8::is_ascii_hexdigit) {
        return Ok(ResetTarget::Object(target.to_ascii_lowercase()));
    }
    Ok(ResetTarget::Revision(target))
}

const HEADS: &[u8] = b"refs/heads/";
const TAGS: &[u8] = b"refs/tags/";

impl RefPolicy {
    /// A matched rule is observable in the ref map even if both prefixes are equal.
    pub(crate) fn rename_ref(&self, full: &[u8]) -> Option<Vec<u8>> {
        if let Some(name) = full.strip_prefix(HEADS) {
            rename(HEADS, name, self.branch_rename.as_ref())
        } else {
            rename(TAGS, full.strip_prefix(TAGS)?, self.tag_rename.as_ref())
        }
    }

    /// Annotated tag headers carry a short name rather than a full ref.
    pub(crate) fn tag_name<'a>(&self, name: &'a [u8]) -> Cow<'a, [u8]> {
        match rename(b"", name, self.tag_rename.as_ref()) {
            Some(renamed) => Cow::Owned(renamed),
            None => Cow::Borrowed(name),
        }
    }
}

fn rename(namespace: &[u8], name: &[u8], rule: Option<&(Vec<u8>, Vec<u8>)>) -> Option<Vec<u8>> {
    let (old, new) = rule?;
    let suffix = name.strip_prefix(old.as_slice())?;
    Some([namespace, new.as_slice(), suffix].concat())
}

impl RefUpdates {
    /// Deleting a missing source is unnecessary for a separate import target.
    /// Every existing source must have a replacement in the same batch or
    /// the repository before we can safely remove it.
    pub(crate) fn plan_deletes(
        &mut self,
        before: &RefSnapshot,
        renames: &RefMap,
    ) -> Result<(), DomainError> {
        for (old, new) in renames {
            if old == new || !before.contains_key(String::from_utf8_lossy(old).as_ref()) {
                continue;
            }
            if !before.contains_key(String::from_utf8_lossy(new).as_ref())
                && !self.set.contains_key(new)
            {
                return Err(DomainError::MissingReplacement);
            }
            self.delete.push(old.clone());
        }
        Ok(())
    }

    /// Called only after the whole batch succeeds. Reuse the snapshot so
    /// selecting HEAD never requires another scan of the repository.
    pub(crate) fn apply_to(self, mut refs: RefSnapshot) -> RefSnapshot {
        for (name, oid) in self.set {
            refs.insert(
                String::from_utf8_lossy(&name).into_owned(),
                String::from_utf8_lossy(&oid).into_owned(),
            );
        }
        for name in self.delete {
            refs.remove(String::from_utf8_lossy(&name).as_ref());
        }
        refs
    }
}

impl RefChanges {
    /// Resolve all retained commits before the first ref mutation. Only a
    /// pruned commit has no destination, a missing import mark is an error.
    pub(crate) fn resolve_commits(
        &mut self,
        marks: &TargetMarks,
    ) -> Result<CommitMap, DomainError> {
        std::mem::take(&mut self.commit_pairs)
            .into_iter()
            .map(|(old, mark)| {
                let target = mark
                    .map(|n| marks.get(&n).cloned().ok_or(DomainError::MissingCommitMark))
                    .transpose()?;
                Ok((old, target))
            })
            .collect()
    }

    /// If the current branch still exists, leave HEAD alone. Otherwise prefer
    /// its explicit rename, then a rewritten branch, then a deterministic fallback.
    pub(crate) fn head_target<'a>(
        &self,
        current: Option<&str>,
        refs: &'a RefSnapshot,
    ) -> Option<&'a str> {
        let existing = |name: &[u8]| {
            refs.get_key_value(String::from_utf8_lossy(name).as_ref())
                .map(|(name, _)| name.as_str())
        };
        if let Some(current) = current {
            if refs.contains_key(current) {
                return None;
            }
            if let Some((_, new)) = self
                .ref_renames
                .iter()
                .find(|(old, _)| old.as_slice() == current.as_bytes())
            {
                if let Some(name) = existing(new) {
                    return Some(name);
                }
            }
        }
        self.updated_branch_refs
            .iter()
            .find_map(|name| existing(name))
            .or_else(|| {
                // With no rewritten branches, a detached checkout stays detached.
                current?;
                refs.keys()
                    .map(String::as_str)
                    .filter(|name| name.starts_with("refs/heads/"))
                    .min()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_and_tag_rules_preserve_non_utf8_suffixes_and_stay_in_their_namespace() {
        let policy = RefPolicy {
            branch_rename: Some((b"v".to_vec(), b"branch/".to_vec())),
            tag_rename: Some((b"v".to_vec(), b"release-".to_vec())),
        };
        assert_eq!(
            policy.rename_ref(b"refs/heads/v1/\xff"),
            Some(b"refs/heads/branch/1/\xff".to_vec())
        );
        assert_eq!(policy.rename_ref(b"refs/remotes/origin/v1"), None);
        assert_eq!(policy.rename_ref(b"refs/heads/dev1"), None);
        let short = policy.tag_name(b"v1/\xff");
        assert_eq!(short.as_ref(), b"release-1/\xff");
        assert_eq!(
            policy.rename_ref(b"refs/tags/v1/\xff"),
            Some([TAGS, short.as_ref()].concat())
        );
    }

    #[test]
    fn removing_a_prefix_can_target_an_existing_annotated_tag() {
        let policy = RefPolicy {
            tag_rename: Some((b"old/".to_vec(), Vec::new())),
            ..Default::default()
        };
        assert_eq!(policy.tag_name(b"old/v1"), policy.tag_name(b"v1"));
        assert_eq!(policy.rename_ref(b"refs/tags/v1"), None);
        assert_eq!(
            policy.rename_ref(b"refs/tags/old/v1"),
            Some(b"refs/tags/v1".to_vec())
        );
    }

    #[test]
    fn empty_and_identical_prefixes_are_matches() {
        let policy = RefPolicy {
            branch_rename: Some((Vec::new(), b"archive/".to_vec())),
            tag_rename: Some((b"v".to_vec(), b"v".to_vec())),
        };
        assert_eq!(
            policy.rename_ref(b"refs/heads/main"),
            Some(b"refs/heads/archive/main".to_vec())
        );
        assert_eq!(
            policy.rename_ref(b"refs/tags/v1"),
            Some(b"refs/tags/v1".to_vec())
        );
    }

    fn snapshot(names: &[&str]) -> RefSnapshot {
        names
            .iter()
            .map(|name| (name.to_string(), "tip".into()))
            .collect()
    }

    #[test]
    fn updates_and_deletes_share_one_snapshot_and_deletes_win() {
        let before = snapshot(&["refs/heads/main", "refs/heads/old", "refs/tags/v1"]);
        assert_eq!(RefUpdates::default().apply_to(before.clone()), before);
        let mut updates = RefUpdates::default();
        let changes = RefChanges {
            ref_renames: [(b"refs/heads/old".to_vec(), b"refs/heads/new".to_vec())].into(),
            ..Default::default()
        };
        assert!(updates.plan_deletes(&before, &changes.ref_renames).is_err());
        updates
            .set
            .insert(b"refs/heads/main".to_vec(), b"edited".to_vec());
        updates
            .set
            .insert(b"refs/heads/new".to_vec(), b"created".to_vec());
        updates
            .set
            .insert(b"refs/heads/old".to_vec(), b"deleted".to_vec());
        updates.plan_deletes(&before, &changes.ref_renames).unwrap();
        let after = updates.apply_to(before);
        assert_eq!(after.len(), 3);
        assert_eq!(after["refs/heads/main"], "edited");
        assert_eq!(after["refs/heads/new"], "created");
        assert_eq!(after["refs/tags/v1"], "tip");
        assert!(!after.contains_key("refs/heads/old"));
    }

    #[test]
    fn head_prefers_surviving_then_renamed_then_updated_then_first_branch() {
        let refs = snapshot(&[
            "refs/heads/a",
            "refs/heads/b",
            "refs/heads/c",
            "refs/tags/v1",
        ]);
        let mut changes = RefChanges {
            updated_branch_refs: [b"refs/heads/b".to_vec()].into(),
            ref_renames: [(b"refs/heads/old".to_vec(), b"refs/heads/c".to_vec())].into(),
            ..Default::default()
        };
        assert_eq!(changes.head_target(Some("refs/heads/a"), &refs), None);
        assert_eq!(
            changes.head_target(Some("refs/heads/old"), &refs),
            Some("refs/heads/c")
        );
        assert_eq!(changes.head_target(None, &refs), Some("refs/heads/b"));
        changes.updated_branch_refs.clear();
        assert_eq!(changes.head_target(None, &refs), None);
        assert_eq!(
            changes.head_target(Some("refs/heads/gone"), &refs),
            Some("refs/heads/a")
        );
        assert_eq!(
            changes.head_target(Some("refs/heads/gone"), &snapshot(&["refs/tags/v1"])),
            None
        );
    }
}
