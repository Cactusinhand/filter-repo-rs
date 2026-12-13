//! Selector matches in the local fast-export stream. No second history walk.
use std::collections::BTreeSet;

use crate::{filechange, plan::PathPolicy, Options};
use serde_json::{json, Value};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Preview {
    refs: BTreeSet<String>,
    total: usize,
    selected: usize,
}

impl Preview {
    pub(crate) fn observe_ref(&mut self, line: &[u8]) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if let Some(name) = line
            .strip_prefix(b"commit ")
            .or_else(|| line.strip_prefix(b"reset "))
        {
            self.refs.insert(String::from_utf8_lossy(name).into_owned());
        } else if let Some(name) = line.strip_prefix(b"tag ") {
            self.refs
                .insert(format!("refs/tags/{}", String::from_utf8_lossy(name)));
        }
    }

    pub(crate) fn observe_change(&mut self, line: &[u8], policy: &PathPolicy) {
        if let Some(selected) = filechange::selected_change(line, policy) {
            self.total += 1;
            self.selected += usize::from(selected);
        }
    }

    pub(crate) fn report(&self, opts: &Options, commits: usize) -> Value {
        let matched = if opts.invert_paths && opts.path_policy().has_selectors() {
            self.total - self.selected
        } else {
            self.selected
        };
        let text = |path: &Vec<u8>| String::from_utf8_lossy(path).into_owned();
        json!({
            "schema_version": 1,
            "status": if matched == 0 { "no_match" } else { "matched" },
            "scope": {
                "refs": opts.refs,
                "effective_refs": self.refs,
                "partial": opts.partial,
                "local_only": true,
            },
            "selectors": {
                "path_rule": "byte_prefix",
                "paths": opts.paths.iter().map(text).collect::<Vec<_>>(),
                "globs": opts.path_globs.iter().map(text).collect::<Vec<_>>(),
                "regexes": opts.path_regexes.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
                "invert_paths": opts.invert_paths,
                "path_renames": opts.path_renames.iter().map(|(a,b)| [text(a),text(b)]).collect::<Vec<_>>(),
            },
            "count_unit": "file_change",
            "counts": { "total": self.total, "matched": matched, "selected": self.selected },
            "commits_processed": commits,
        })
    }
}
