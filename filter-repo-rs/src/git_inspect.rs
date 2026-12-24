//! Repository metadata and the optional checkout snapshot for analysis.
use std::io;
use std::process::Command;

use crate::git_reader::GitReader;
use crate::gitutil;
use filter_repo_core::inspection::{CheckoutEntry, Footprint, HistoryVisitor, RepositoryReader};

impl RepositoryReader for GitReader<'_> {
    fn visit_history(&self, visitor: &mut dyn HistoryVisitor) -> io::Result<()> {
        self.visit_analysis(visitor)
    }

    fn workdir(&self) -> String {
        self.repo.display().to_string()
    }

    fn footprint(&self) -> io::Result<Footprint> {
        let args = ["count-objects", "-v"];
        let output = Command::new("git")
            .current_dir(self.repo)
            .args(args)
            .stderr(self.diagnostics())
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!("git {args:?} failed")));
        }
        Ok(parse_footprint(&String::from_utf8_lossy(&output.stdout)))
    }

    fn refs(&self) -> io::Result<Vec<String>> {
        Ok(gitutil::get_all_refs(self.repo)?.into_keys().collect())
    }

    fn visit_checkout(&self, visit: &mut dyn FnMut(CheckoutEntry<'_>)) -> io::Result<()> {
        let output = Command::new("git")
            .current_dir(self.repo)
            .args(["ls-tree", "-r", "-z", "--long", "HEAD"])
            .output()?;
        // An unborn HEAD or failed ls-tree provides no checkout context.
        if output.status.success() {
            visit_records(&output.stdout, visit);
        }
        Ok(())
    }
}

fn parse_footprint(text: &str) -> Footprint {
    let mut footprint = Footprint::default();
    for line in text.lines() {
        let (key, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.trim().parse::<u64>().unwrap_or(0);
        // Without -H, count-objects reports disk sizes in KiB.
        match key.trim() {
            "count" => footprint.loose_objects = value,
            "size" => footprint.loose_size_bytes = value * 1024,
            "in-pack" => footprint.packed_objects = value,
            "size-pack" => footprint.packed_size_bytes = value * 1024,
            _ => {}
        }
    }
    footprint
}

fn visit_records(output: &[u8], visit: &mut dyn FnMut(CheckoutEntry<'_>)) {
    for record in output.split(|&b| b == 0) {
        // Only the first tab separates metadata from the unquoted path.
        let Some(tab) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&record[..tab]);
        let path = String::from_utf8_lossy(&record[tab + 1..]);
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let kind = fields.next().unwrap_or("");
        let _oid = fields.next();
        let size = fields.next().and_then(|field| field.parse().ok());
        visit(CheckoutEntry {
            mode,
            kind,
            size,
            path: &path,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footprint_converts_only_sizes_and_ignores_unknown_fields() {
        let footprint = parse_footprint(
            "count: 11\nsize: 17\nin-pack: 29\npacks: 2\nsize-pack: 31\nsize-garbage: 7\n",
        );
        assert_eq!(footprint.loose_objects, 11);
        assert_eq!(footprint.loose_size_bytes, 17 * 1024);
        assert_eq!(footprint.packed_objects, 29);
        assert_eq!(footprint.packed_size_bytes, 31 * 1024);
        assert_eq!(parse_footprint("count: invalid\n").loose_objects, 0);
    }

    #[test]
    fn checkout_preserves_path_whitespace_and_handles_non_utf8_and_gitlinks() {
        let records = b"100644 blob aaaa     42\tdir/a b\tc\0\
                        malformed\0\
                        120000 blob bbbb      3\tbad\xffname\0\
                        160000 commit cccc    -\tmodules/sub\0";
        let mut entries = Vec::new();
        visit_records(records, &mut |e| {
            entries.push((
                e.mode.to_owned(),
                e.kind.to_owned(),
                e.size,
                e.path.to_owned(),
            ));
        });
        assert_eq!(
            entries,
            [
                (
                    "100644".into(),
                    "blob".into(),
                    Some(42),
                    "dir/a b\tc".into()
                ),
                (
                    "120000".into(),
                    "blob".into(),
                    Some(3),
                    "bad\u{fffd}name".into()
                ),
                ("160000".into(), "commit".into(), None, "modules/sub".into()),
            ]
        );
    }
}
