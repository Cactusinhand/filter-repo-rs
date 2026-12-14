//! Presentation for the scoped path selector preview.
use crate::plan::{Preview, RewritePlan, RewriteResult};
use serde_json::{json, Value};

pub(crate) fn present(plan: &RewritePlan, result: RewriteResult) {
    let commits = result.statistics.commits_processed;
    if let Some(preview) = result.preview {
        println!("{}", preview.report(plan, commits));
    } else if !plan.output_policy.quiet {
        eprintln!("Preview complete ({commits} commits). No history written.");
    }
}

impl Preview {
    fn report(&self, plan: &RewritePlan, commits: usize) -> Value {
        let policy = &plan.path_policy;
        let matched = if policy.invert_paths && policy.has_selectors() {
            self.total - self.selected
        } else {
            self.selected
        };
        let text = |path: &Vec<u8>| String::from_utf8_lossy(path).into_owned();
        json!({
            "schema_version": 1,
            "status": if matched == 0 { "no_match" } else { "matched" },
            "scope": {
                "refs": plan.scope.refs,
                "effective_refs": self.refs,
                "partial": plan.scope.partial,
                "local_only": true,
            },
            "selectors": {
                "path_rule": "byte_prefix",
                "paths": policy.paths.iter().map(text).collect::<Vec<_>>(),
                "globs": policy.path_globs.iter().map(text).collect::<Vec<_>>(),
                "regexes": policy.path_regexes.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
                "invert_paths": policy.invert_paths,
                "path_renames": policy.path_renames.iter().map(|(a,b)| [text(a),text(b)]).collect::<Vec<_>>(),
            },
            "count_unit": "file_change",
            "counts": { "total": self.total, "matched": matched, "selected": self.selected },
            "commits_processed": commits,
        })
    }
}
