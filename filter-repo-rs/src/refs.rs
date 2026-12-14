//! Byte-prefix rewrites for ref names, independent of stream framing and ref storage.
use std::borrow::Cow;

use crate::plan::RefPolicy;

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
}
