//! Count branch reflog entries without launching a child for every ref.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::gitutil::{self, ChildGuard};
use filter_repo_core::object_id::ObjectFormat;

pub(super) fn counts(repo: &Path) -> io::Result<Vec<(String, usize)>> {
    let names = gitutil::list_all_reflogs(repo)?;
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let logs = gitutil::git_dir(repo)?.join("logs");
    let mut result = Vec::with_capacity(names.len());
    let mut branches = Vec::new();
    for name in names {
        // Git may omit rows for non-commit objects. Keep its original
        // semantics for tags and custom refs.
        if name.starts_with("refs/heads/") || name.starts_with("refs/remotes/") {
            let count = record_count(&logs.join(&name))
                .map_err(|e| gitutil::stage_error("reading reflog", e))?;
            branches.push((name, count));
        } else {
            let count = gitutil::read_existing_reflog(repo, &name)?.len();
            result.push((name, count));
        }
    }
    if branches.len() <= 8 {
        for (name, count) in branches {
            if gitutil::read_existing_reflog(repo, &name)?.len() != count {
                return Err(invalid());
            }
            result.push((name, count));
        }
        return Ok(result);
    }

    let format = gitutil::object_format(repo)?;
    let mut batch = Vec::new();
    let mut bytes = 0;
    for (name, count) in &branches {
        // Bound both the command line (including on Windows) and Git's
        // working set when walking large numbers of independent logs.
        if !batch.is_empty() && (batch.len() == 128 || bytes + name.len() >= 16 * 1024) {
            read_batch(repo, format, &batch)?;
            batch.clear();
            bytes = 0;
        }
        bytes += name.len() + 1;
        batch.push((name.as_str(), *count));
    }
    read_batch(repo, format, &batch)?;
    result.extend(branches);
    Ok(result)
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Incomplete or invalid git reflog response",
    )
}

// A missing log and malformed physical records can both produce a successful
// but empty git reflog show. Check coverage independently, including empty
// files left behind by reflog expiration. Never retain or print log messages.
fn record_count(path: &Path) -> io::Result<usize> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid());
    }
    let mut reader = BufReader::new(File::open(path)?);
    let mut lines = 0;
    let mut complete = true;
    loop {
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            return if complete { Ok(lines) } else { Err(invalid()) };
        }
        lines += bytes.iter().filter(|&&b| b == b'\n').count();
        complete = bytes.ends_with(b"\n");
        let len = bytes.len();
        reader.consume(len);
    }
}

fn read_batch(repo: &Path, format: ObjectFormat, names: &[(&str, usize)]) -> io::Result<()> {
    let mut counts: HashMap<_, _> = names.iter().map(|&(name, _)| (name, 0usize)).collect();
    if counts.len() != names.len() {
        return Err(invalid());
    }
    let mut child = ChildGuard::new(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "reflog",
                "show",
                "--no-color",
                "--no-show-signature",
                "--no-notes",
                "--format=%gD%x09%H",
            ])
            .args(names.iter().map(|(name, _)| name))
            .arg("--")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let stdout = child.child_mut().stdout.take().ok_or_else(invalid)?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    while reader.read_line(&mut line)? != 0 {
        let (selector, oid) = line
            .strip_suffix('\n')
            .and_then(|row| row.split_once('\t'))
            .ok_or_else(invalid)?;
        let (name, index) = selector
            .strip_suffix('}')
            .and_then(|s| s.rsplit_once("@{"))
            .ok_or_else(invalid)?;
        let count = counts.get_mut(name).ok_or_else(invalid)?;
        if index.parse::<usize>().ok() != Some(*count)
            || ObjectFormat::from_hex(oid.trim_end_matches('\r').as_bytes()) != Some(format)
        {
            return Err(invalid());
        }
        *count += 1;
        line.clear();
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "git reflog show failed: {status}"
        )));
    }
    if names
        .iter()
        .any(|&(name, expected)| counts[name] != expected)
    {
        return Err(invalid());
    }
    Ok(())
}
