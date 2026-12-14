//! Identity rules compiled from readers and applied to raw commit headers.
use std::borrow::Cow;
use std::io::{self, BufRead};

use aho_corasick::AhoCorasick;
use regex::Regex;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum DatePolicy {
    #[default]
    Preserve,
    Shift(i64),
    Set(i64),
}

#[derive(Default)]
pub(crate) struct IdentityPolicy {
    pub author: Option<AuthorRewriter>,
    pub committer: Option<AuthorRewriter>,
    pub email: Option<AuthorRewriter>,
    pub mailmap: Option<MailmapRewriter>,
}

impl IdentityPolicy {
    pub(crate) fn rewrite<'a>(&self, line: &'a [u8], date: DatePolicy) -> Cow<'a, [u8]> {
        rewrite_commit_identity_line(
            line,
            date,
            self.author.as_ref(),
            self.committer.as_ref(),
            self.email.as_ref(),
            self.mailmap.as_ref(),
        )
    }
}

pub(crate) fn rewrite_commit_identity_line<'a>(
    line: &'a [u8],
    date: DatePolicy,
    author_rewriter: Option<&AuthorRewriter>,
    committer_rewriter: Option<&AuthorRewriter>,
    email_rewriter: Option<&AuthorRewriter>,
    mailmap_rewriter: Option<&MailmapRewriter>,
) -> Cow<'a, [u8]> {
    let role = if line.starts_with(b"author ") {
        author_rewriter
    } else if line.starts_with(b"committer ") {
        committer_rewriter
    } else {
        return Cow::Borrowed(line);
    };

    // The presence of a mailmap disables all other rules, even on a miss.
    // Otherwise email rules run before the role-specific full-line rewrite.
    let rewritten = if let Some(mailmap) = mailmap_rewriter {
        mailmap.rewrite_line(line)
    } else if let Some(email) = email_rewriter {
        let updated = rewrite_email_line(line, Some(email));
        match role {
            Some(rules) => rules.rewrite(&updated),
            None => updated,
        }
    } else if let Some(rules) = role {
        rules.rewrite(line)
    } else if author_rewriter.is_none() && committer_rewriter.is_none() {
        return rewrite_timestamp_line(line, date);
    } else {
        // The compatibility helper owns identity lines when either role is configured.
        line.to_vec()
    };
    match rewrite_timestamp_line(&rewritten, date) {
        Cow::Owned(updated) => Cow::Owned(updated),
        Cow::Borrowed(_) => Cow::Owned(rewritten),
    }
}

pub(crate) fn rewrite_timestamp_line(line: &[u8], date: DatePolicy) -> Cow<'_, [u8]> {
    if matches!(date, DatePolicy::Preserve)
        || !(line.starts_with(b"author ") || line.starts_with(b"committer "))
    {
        return Cow::Borrowed(line);
    }
    let Ok(text) = std::str::from_utf8(line) else {
        return Cow::Borrowed(line);
    };
    let Some((identity, suffix)) = text.rsplit_once('>') else {
        return Cow::Borrowed(line);
    };
    let mut parts = suffix.split_whitespace();
    let (Some(Ok(timestamp)), Some(zone)) = (parts.next().map(str::parse::<i64>), parts.next())
    else {
        return Cow::Borrowed(line);
    };
    let updated = match date {
        DatePolicy::Set(ts) => ts,
        DatePolicy::Shift(offset) => timestamp.saturating_add(offset),
        DatePolicy::Preserve => timestamp,
    };
    Cow::Owned(format!("{identity}> {updated} {zone}\n").into_bytes())
}

#[derive(Clone)]
pub struct AuthorRewriter {
    replacements: Vec<String>,
    ac: Option<AhoCorasick>,
}

impl AuthorRewriter {
    pub fn from_reader<R: BufRead>(reader: R) -> io::Result<Self> {
        let mut patterns = Vec::new();
        let mut replacements = Vec::new();
        for line in reader.lines() {
            let line = line?;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((old, new)) = line.split_once("==>") {
                let old = old.trim();
                if !old.is_empty() {
                    patterns.push(old.to_string());
                    replacements.push(new.trim().to_string());
                }
            }
        }
        let ac = if patterns.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::new(&patterns)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
            )
        };
        Ok(Self { replacements, ac })
    }

    pub fn rewrite(&self, text: &[u8]) -> Vec<u8> {
        match (&self.ac, std::str::from_utf8(text)) {
            (Some(ac), Ok(text)) => ac.replace_all(text, &self.replacements).into_bytes(),
            _ => text.to_vec(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ac.is_none()
    }
}

#[derive(Clone)]
struct MailmapEntry {
    old_email: String,
    new_name: String,
    new_email: String,
}

#[derive(Clone)]
pub struct MailmapRewriter {
    entries: Vec<MailmapEntry>,
}

impl MailmapRewriter {
    pub fn from_reader<R: BufRead>(reader: R) -> io::Result<Self> {
        let parser = Regex::new(r"^(?:([^<]*?)\s+)?<([^>]+)>\s+(?:<([^>]+)>|([^<]*?)\s+<([^>]+)>)")
            .expect("mailmap regex pattern is valid");
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = line?;
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(caps) = parser.captures(line) {
                if let Some(old) = caps.get(3).or_else(|| caps.get(5)) {
                    entries.push(MailmapEntry {
                        old_email: old.as_str().trim().to_string(),
                        new_name: caps
                            .get(1)
                            .map(|m| m.as_str().trim().to_string())
                            .unwrap_or_default(),
                        new_email: caps[2].trim().to_string(),
                    });
                }
            }
        }
        Ok(Self { entries })
    }

    pub fn rewrite_line(&self, line: &[u8]) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(line) else {
            return line.to_vec();
        };
        let Some((role @ ("author" | "committer"), identity)) = text.split_once(' ') else {
            return line.to_vec();
        };
        let Some((name, rest)) = identity.split_once('<') else {
            return line.to_vec();
        };
        let Some((email, suffix)) = rest.split_once('>') else {
            return line.to_vec();
        };
        // The first matching line wins when multiple entries share an old address.
        let Some(entry) = self.entries.iter().find(|e| e.old_email == email) else {
            return line.to_vec();
        };
        let name = if entry.new_name.is_empty() {
            name.trim_end()
        } else {
            &entry.new_name
        };
        let email = if entry.new_email.is_empty() {
            email
        } else {
            &entry.new_email
        };
        let space = if name.is_empty() { "" } else { " " };
        format!("{role} {name}{space}<{email}>{suffix}").into_bytes()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

pub fn rewrite_author_line(line: &[u8], rewriter: Option<&AuthorRewriter>) -> Vec<u8> {
    rewriter.map_or_else(|| line.to_vec(), |rules| rules.rewrite(line))
}

pub fn rewrite_email_line(line: &[u8], rewriter: Option<&AuthorRewriter>) -> Vec<u8> {
    let Some(rules) = rewriter.filter(|r| !r.is_empty()) else {
        return line.to_vec();
    };
    let Ok(text) = std::str::from_utf8(line) else {
        return line.to_vec();
    };
    let Some((prefix, rest)) = text.split_once('<') else {
        return line.to_vec();
    };
    let Some((email, suffix)) = rest.split_once('>') else {
        return line.to_vec();
    };
    let rewritten = rules.rewrite(email.as_bytes());
    [prefix.as_bytes(), b"<", &rewritten, b">", suffix.as_bytes()].concat()
}

pub fn rewrite_mailmap_line(line: &[u8], rewriter: Option<&MailmapRewriter>) -> Vec<u8> {
    rewriter.map_or_else(|| line.to_vec(), |rules| rules.rewrite_line(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn mailmap_rewrite_replaces_name_and_email_in_author_line() {
        let rw = MailmapRewriter::from_reader(Cursor::new(
            "New Name <new@example.com> <old@example.com>\n",
        ))
        .unwrap();
        let line = b"author Old Name <old@example.com> 1700000000 +0800\n";
        let rewritten = rw.rewrite_line(line);
        assert_eq!(
            rewritten,
            b"author New Name <new@example.com> 1700000000 +0800\n"
        );
    }

    #[test]
    fn mailmap_rewrite_preserves_name_when_rule_has_only_new_email() {
        let rw = MailmapRewriter::from_reader(Cursor::new("<new@example.com> <old@example.com>\n"))
            .unwrap();
        let line = b"author Old Name <old@example.com> 1700000000 +0800\n";
        let rewritten = rw.rewrite_line(line);
        assert_eq!(
            rewritten,
            b"author Old Name <new@example.com> 1700000000 +0800\n"
        );
    }

    #[test]
    fn mailmap_suppresses_individual_rules_even_on_misses_and_dates_apply_last() {
        let policy = IdentityPolicy {
            author: Some(AuthorRewriter::from_reader(&b"Old==>Other\n"[..]).unwrap()),
            email: Some(AuthorRewriter::from_reader(&b"example.com==>example.net\n"[..]).unwrap()),
            mailmap: Some(
                MailmapRewriter::from_reader(
                    &b"Mapped <first@example.com> <old@example.com>\n\
                Later <other@example.com> <old@example.com>\n"[..],
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        assert_eq!(
            policy
                .rewrite(
                    b"author Old <old@example.com> 10 +0530\n",
                    DatePolicy::Shift(-3)
                )
                .as_ref(),
            b"author Mapped <first@example.com> 7 +0530\n"
        );
        assert_eq!(
            policy
                .rewrite(
                    b"author Old <unmapped@example.com> 10 +0530\n",
                    DatePolicy::Set(42)
                )
                .as_ref(),
            b"author Old <unmapped@example.com> 42 +0530\n"
        );
    }

    #[test]
    fn role_rules_see_the_updated_email_and_only_apply_to_their_own_header() {
        let policy = IdentityPolicy {
            author: Some(AuthorRewriter::from_reader(&b"updated@==>author@\n"[..]).unwrap()),
            committer: Some(AuthorRewriter::from_reader(&b"updated@==>committer@\n"[..]).unwrap()),
            email: Some(AuthorRewriter::from_reader(&b"old@==>updated@\n"[..]).unwrap()),
            ..Default::default()
        };
        assert_eq!(
            policy
                .rewrite(
                    b"author old@ <old@example.org> 4 -0100\n",
                    DatePolicy::Preserve
                )
                .as_ref(),
            b"author old@ <author@example.org> 4 -0100\n"
        );
        assert_eq!(
            policy
                .rewrite(
                    b"committer old@ <old@example.org> 4 -0100\n",
                    DatePolicy::Shift(1)
                )
                .as_ref(),
            b"committer old@ <committer@example.org> 5 -0100\n"
        );
    }

    #[test]
    fn timestamps_saturate_and_unaffected_bytes_stay_borrowed() {
        let policy = IdentityPolicy::default();
        let line = b"author Tester <a@b> 9223372036854775806 +0000\n";
        assert_eq!(
            policy.rewrite(line, DatePolicy::Shift(4)).as_ref(),
            b"author Tester <a@b> 9223372036854775807 +0000\n"
        );
        assert!(matches!(
            policy.rewrite(line, DatePolicy::Preserve),
            Cow::Borrowed(_)
        ));
        for invalid in [
            &b"author \xff <a@b> 4 +0000\n"[..],
            b"committer Tester <a@b> unknown +0000\n",
            b"author Tester <a@b> 4\n",
            b"tagger Tester <a@b> 4 +0000\n",
        ] {
            let rewritten = policy.rewrite(invalid, DatePolicy::Set(10));
            assert!(matches!(rewritten, Cow::Borrowed(_)));
            assert_eq!(rewritten.as_ref(), invalid);
        }
    }
}
