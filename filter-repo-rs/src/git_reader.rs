//! Git transport shared by the read-only use cases. Pipe management stays here;
//! the caller selects which objects need more than their type and size.
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use crate::gitutil::{format_child_stderr, join_optional_reader, spawn_reader, ChildGuard};
use filter_repo_core::inspection::{Inventory, Object, ObjectReader};
use filter_repo_core::object_id::ObjectFormat;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Analysis,
    QuietAnalysis,
    Detection,
}

pub(crate) struct GitReader<'a> {
    pub(crate) repo: &'a Path,
    mode: Mode,
}

#[derive(Clone, Copy)]
enum Query {
    Reachable,
    Metadata,
    Contents,
}

impl Query {
    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Reachable => &["rev-list", "--objects", "--all"],
            Self::Metadata => &[
                "cat-file",
                "--batch-check=%(objectname) %(objecttype) %(objectsize)",
            ],
            Self::Contents => &["cat-file", "--batch"],
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Reachable => "git rev-list --objects --all",
            Self::Metadata => "git cat-file --batch-check",
            Self::Contents => "git cat-file --batch",
        }
    }

    fn failure(self, stderr: &[u8]) -> io::Error {
        match self {
            Self::Reachable => io::Error::other(format!(
                "{} failed: {}",
                self.label(),
                String::from_utf8_lossy(stderr).trim()
            )),
            Self::Metadata | Self::Contents => {
                let context = match self {
                    Self::Metadata => "collecting blob metadata",
                    _ => "scanning blobs",
                };
                io::Error::other(format!(
                    "{} failed while {context}: {}",
                    self.label(),
                    format_child_stderr(stderr)
                ))
            }
        }
    }
}

impl<'a> GitReader<'a> {
    pub(crate) fn analysis(repo: &'a Path, verbose: bool) -> Self {
        let mode = if verbose {
            Mode::Analysis
        } else {
            Mode::QuietAnalysis
        };
        Self { repo, mode }
    }

    pub(crate) fn detection(repo: &'a Path) -> Self {
        Self {
            repo,
            mode: Mode::Detection,
        }
    }

    pub(crate) fn diagnostics(&self) -> Stdio {
        match self.mode {
            Mode::Analysis => Stdio::inherit(),
            Mode::QuietAnalysis => Stdio::null(),
            Mode::Detection => Stdio::piped(),
        }
    }

    /// The writer must run concurrently: both pipes can fill on large histories.
    /// All pipes are closed and the child reaped before joining even on read errors.
    fn query<'id, T>(
        &self,
        query: Query,
        ids: impl Iterator<Item = &'id str> + Send,
        read: impl FnOnce(&mut dyn BufRead) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut cmd = Command::new("git");
        if self.mode == Mode::Detection {
            cmd.arg("-C").arg(self.repo);
        } else {
            cmd.current_dir(self.repo);
        }
        if !matches!(query, Query::Reachable) {
            cmd.stdin(Stdio::piped());
        }
        cmd.args(query.args())
            .stdout(Stdio::piped())
            .stderr(self.diagnostics());
        let mut child = ChildGuard::new(cmd.spawn()?);
        let stdin = child.child_mut().stdin.take();
        let stdout = child
            .child_mut()
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("failed to capture git stdout"))?;
        let stderr = child.child_mut().stderr.take().map(spawn_reader);

        thread::scope(move |scope| {
            let writer = stdin.map(|pipe| {
                scope.spawn(move || {
                    let mut out = BufWriter::new(pipe);
                    for id in ids {
                        out.write_all(id.as_bytes())?;
                        out.write_all(b"\n")?;
                    }
                    out.flush()
                })
            });
            let result = read(&mut BufReader::new(stdout));
            // EOF closes the producer side; preserve the real exit status when
            // Git itself failed. A parse error mid-stream must stop the child.
            let aborted = result
                .as_ref()
                .is_err_and(|e| e.kind() != io::ErrorKind::UnexpectedEof);
            if aborted {
                let _ = child.child_mut().kill();
            }
            let status = child.wait();
            drop(child);
            let written = writer
                .map(|worker| {
                    worker.join().map_err(|_| {
                        io::Error::other(format!("{} writer thread panicked", query.label()))
                    })?
                })
                .transpose();
            let stderr = join_optional_reader(stderr, query.label());
            if aborted {
                return result;
            }
            let status = status?;
            let stderr = stderr?;
            if !status.success() {
                return Err(if self.mode == Mode::Detection {
                    query.failure(&stderr)
                } else {
                    io::Error::other(format!("{} failed: {status}", query.label()))
                });
            }
            written?;
            result
        })
    }
}

impl GitReader<'_> {
    /// Read only an annotation's direct target and embedded name. Stream
    /// past messages and signatures, checking every byte count and delimiter.
    pub(crate) fn tag_headers(
        &self,
        ids: &[String],
        visit: impl FnMut(&str, &str, Option<&str>) -> io::Result<()>,
    ) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.query(Query::Contents, ids.iter().map(String::as_str), |reader| {
            read_tag_headers(reader, ids, visit)
        })
    }

    /// Resolve annotated and nested tags in one Git process. Older versions
    /// of for-each-ref peel only one layer of an annotated tag.
    pub(crate) fn peel_refs(
        &self,
        ids: &[String],
        mut visit: impl FnMut(usize, &[u8], &[u8], u64) -> io::Result<()>,
    ) -> io::Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.query(Query::Metadata, ids.iter().map(String::as_str), |reader| {
            let mut line = Vec::new();
            for i in 0..ids.len() {
                line.clear();
                reader.take(128).read_until(b'\n', &mut line)?;
                let (id, kind, size) = crate::git_objects::parse_object(&line)?;
                visit(i, id, kind, size)?;
            }
            if !reader.fill_buf()?.is_empty() {
                return Err(io::Error::other("unexpected extra tag metadata"));
            }
            Ok(())
        })
    }
}

impl ObjectReader for GitReader<'_> {
    fn inventory(&self) -> io::Result<Inventory> {
        let mut inventory = self.query(Query::Reachable, std::iter::empty(), |reader| {
            read_reachable(reader, self.mode == Mode::Detection)
        })?;
        if inventory.objects.is_empty() {
            return Ok(inventory);
        }
        let ids = inventory.objects.iter().map(|obj| obj.oid.as_str());
        let metadata = self.query(Query::Metadata, ids, |reader| {
            read_metadata(reader, &inventory.objects)
        })?;
        for (object, (kind, size)) in inventory.objects.iter_mut().zip(metadata) {
            object.kind = kind;
            object.size = size;
        }
        inventory.objects.retain(|obj| !obj.kind.is_empty());
        Ok(inventory)
    }

    fn visit_objects(
        &self,
        objects: &[&Object],
        visit: &mut dyn FnMut(&Object, Vec<u8>),
    ) -> io::Result<()> {
        if objects.is_empty() {
            return Ok(());
        }
        let ids = objects.iter().map(|object| object.oid.as_str());
        self.query(Query::Contents, ids, |reader| {
            read_objects(reader, objects, visit)
        })
    }
}

fn read_reachable(reader: &mut dyn BufRead, detection: bool) -> io::Result<Inventory> {
    let mut indexes: HashMap<String, usize> = HashMap::new();
    let mut objects: Vec<Object> = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        // Detection retains the first path. Analysis retains every path,
        // including those associated with trees.
        let text = if detection {
            String::from_utf8_lossy(&line)
        } else {
            std::borrow::Cow::Borrowed(std::str::from_utf8(&line).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                )
            })?)
        };
        let text = if detection {
            text.trim()
        } else {
            text.trim_end()
        };
        let (oid, path) = text
            .split_once(' ')
            .map_or((text, None), |(id, name)| (id, Some(name)));
        if ObjectFormat::from_hex(oid.as_bytes()).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid object ID from rev-list",
            ));
        }
        if let Some(&idx) = indexes.get(oid) {
            if !detection {
                if let Some(path) = path.filter(|p| !p.is_empty()) {
                    objects[idx].paths.push(path.to_owned());
                }
            }
        } else {
            indexes.insert(oid.to_owned(), objects.len());
            objects.push(Object {
                oid: oid.to_owned(),
                kind: String::new(),
                size: 0,
                paths: path.into_iter().map(str::to_owned).collect(),
            });
        }
        line.clear();
    }
    Ok(Inventory { objects })
}

/// Keep "missing" distinct from malformed or mismatched responses. Only a
/// response for the requested ID may consume its slot in the batch.
fn read_header<'a>(
    reader: &mut dyn BufRead,
    line: &'a mut String,
    expected: &str,
    query: Query,
) -> io::Result<Option<(&'a str, u64)>> {
    line.clear();
    reader.take(256).read_line(line)?;
    if !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete cat-file batch response",
        ));
    }
    let mut fields = line.split_whitespace();
    if fields.next() != Some(expected) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected object ID from git cat-file",
        ));
    }
    match (fields.next(), fields.next(), fields.next()) {
        (Some("missing"), None, None) => Ok(None),
        // Older metadata producers append the on-disk size. Use the logical
        // byte count for the object, even when both values are present.
        (Some(kind @ ("blob" | "tree" | "commit" | "tag")), Some(raw), disk_size)
            if raw.bytes().all(|b| b.is_ascii_digit())
                && disk_size.is_none_or(|s| {
                    matches!(query, Query::Metadata) && s.parse::<u64>().is_ok()
                })
                && fields.next().is_none() =>
        {
            let size = raw.parse().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid cat-file object size")
            })?;
            Ok(Some((kind, size)))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid cat-file batch header",
        )),
    }
}

fn read_tag_headers(
    reader: &mut dyn BufRead,
    ids: &[String],
    mut visit: impl FnMut(&str, &str, Option<&str>) -> io::Result<()>,
) -> io::Result<()> {
    let bad = || io::Error::other("invalid annotated tag batch response");
    let mut header = String::new();
    let mut target = String::new();
    let mut kind = String::new();
    let mut name = String::new();
    for id in ids {
        let Some(("tag", size)) = read_header(reader, &mut header, id, Query::Contents)? else {
            return Err(bad());
        };
        let mut payload = reader.take(size);
        for field in [&mut target, &mut kind, &mut name] {
            field.clear();
            payload.by_ref().take(8192).read_line(field)?;
            if !field.ends_with('\n') {
                return Err(bad());
            }
            field.pop();
        }
        io::copy(&mut payload, &mut io::sink())?;
        if payload.limit() != 0 || !reader.fill_buf()?.starts_with(b"\n") {
            return Err(bad());
        }
        reader.consume(1);
        let oid = target.strip_prefix("object ").ok_or_else(bad)?;
        if ObjectFormat::from_hex(oid.as_bytes()).is_none() || oid.len() != id.len() {
            return Err(bad());
        }
        let inner = match kind.as_str() {
            "type tag" => Some(oid),
            "type commit" | "type tree" | "type blob" => None,
            _ => return Err(bad()),
        };
        visit(id, name.strip_prefix("tag ").ok_or_else(bad)?, inner)?;
    }
    if !reader.fill_buf()?.is_empty() {
        return Err(bad());
    }
    Ok(())
}

fn read_metadata(reader: &mut dyn BufRead, objects: &[Object]) -> io::Result<Vec<(String, u64)>> {
    let mut rows = Vec::with_capacity(objects.len());
    let mut line = String::new();
    for object in objects {
        let row = read_header(reader, &mut line, &object.oid, Query::Metadata)?
            .map(|(kind, size)| (kind.to_owned(), size))
            .unwrap_or_default();
        rows.push(row);
    }
    Ok(rows)
}

fn read_objects(
    reader: &mut dyn BufRead,
    objects: &[&Object],
    visit: &mut dyn FnMut(&Object, Vec<u8>),
) -> io::Result<()> {
    let mut header = String::new();
    for object in objects {
        let Some((kind, size)) = read_header(reader, &mut header, &object.oid, Query::Contents)?
        else {
            continue;
        };
        if kind != object.kind || size != object.size {
            return Err(io::Error::other(
                "cat-file object does not match its metadata",
            ));
        }
        let size =
            usize::try_from(size).map_err(|_| io::Error::other("invalid cat-file object size"))?;
        let mut payload = vec![0; size];
        reader.read_exact(&mut payload)?;
        let mut delimiter = [0; 1];
        reader.read_exact(&mut delimiter)?;
        if delimiter != [b'\n'] {
            return Err(io::Error::other("invalid cat-file payload delimiter"));
        }
        visit(object, payload);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(id: char, kind: &str, size: u64) -> Object {
        Object {
            oid: id.to_string().repeat(40),
            kind: kind.into(),
            size,
            paths: Vec::new(),
        }
    }

    #[test]
    fn reachable_inventory_deduplicates_ids_and_preserves_paths() {
        let a = "a".repeat(40);
        let b = "b".repeat(64);
        let input = format!("{a} src/a file\n{b}\n{a} other\n");
        let inventory = read_reachable(&mut input.as_bytes(), false).unwrap();
        assert_eq!(inventory.objects.len(), 2);
        assert_eq!(inventory.objects[0].paths, ["src/a file", "other"]);
        assert_eq!(inventory.objects[1].oid, b);
        let candidates = read_reachable(&mut input.as_bytes(), true).unwrap();
        assert_eq!(candidates.objects.len(), 2);
        assert_eq!(candidates.objects[1].oid, b);
        assert_eq!(candidates.objects[0].paths, ["src/a file"]);
    }

    #[test]
    fn tag_headers_check_object_identity_payload_size_and_delimiter() {
        let ids = ["a".repeat(40)];
        let inner = "b".repeat(40);
        let tag = format!("object {inner}\ntype tag\ntag v2\n\nannotation\n");
        let data = format!("{} tag {}\n{tag}\n", ids[0], tag.len());
        let mut count = 0;
        read_tag_headers(&mut data.as_bytes(), &ids, |id, name, target| {
            assert_eq!(id, ids[0]);
            assert_eq!(name, "v2");
            assert_eq!(target, Some(inner.as_str()));
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
        for malformed in [
            data.replace(&ids[0], &inner),
            data.replace(" tag ", " blob "),
            data.replace(&inner, "x"),
            data.trim_end().to_owned(),
            format!("{}!", &data[..data.len() - 1]),
            format!("{data}{data}"),
            format!("{} missing\n", ids[0]),
        ] {
            assert!(read_tag_headers(&mut malformed.as_bytes(), &ids, |_, _, _| Ok(())).is_err());
        }
    }

    #[test]
    fn metadata_preserves_types_and_uses_logical_sizes() {
        let requests = [
            object('a', "blob", 10),
            object('b', "tree", 7),
            object('c', "blob", 42),
        ];
        let text = format!(
            "{} blob 10 8\n{} tree 7 5\n{} blob 42 21\n",
            requests[0].oid, requests[1].oid, requests[2].oid
        );
        let rows = read_metadata(&mut text.as_bytes(), &requests).unwrap();
        assert_eq!(
            rows,
            [("blob".into(), 10), ("tree".into(), 7), ("blob".into(), 42)]
        );
    }

    #[test]
    fn explicit_missing_metadata_does_not_shift_the_next_path() {
        let requests = [
            object('a', "blob", 10),
            object('b', "tree", 7),
            object('c', "blob", 42),
        ];
        let text = format!(
            "{} missing\n{} missing\n{} blob 42\n",
            requests[0].oid, requests[1].oid, requests[2].oid
        );
        let rows = read_metadata(&mut text.as_bytes(), &requests).unwrap();
        assert_eq!(
            rows,
            [(String::new(), 0), (String::new(), 0), ("blob".into(), 42)]
        );
    }

    #[test]
    fn malformed_metadata_or_the_wrong_id_aborts_the_batch() {
        let request = object('a', "blob", 10);
        let oid = &request.oid;
        for line in [
            format!("{oid} blob NaN\n"),
            format!("{oid} blob 10 extra\n"),
            format!("{oid} unknown 10\n"),
            format!("{} missing\n", "b".repeat(40)),
        ] {
            assert!(read_metadata(&mut line.as_bytes(), std::slice::from_ref(&request)).is_err());
            assert!(read_objects(
                &mut line.as_bytes(),
                &[&request],
                &mut |_, _| unreachable!()
            )
            .is_err());
        }
    }

    #[test]
    fn a_batch_missing_one_object_still_delivers_the_next_payload_intact() {
        let a = object('a', "blob", 8);
        let b = object('b', "blob", 3);
        let text = format!("{} missing\n{} blob 3\na\0b\n", a.oid, b.oid);
        let mut hits = Vec::new();
        read_objects(&mut text.as_bytes(), &[&a, &b], &mut |obj, bytes| {
            hits.push((obj.oid.clone(), bytes))
        })
        .unwrap();
        assert_eq!(hits, [(b.oid, b"a\0b".to_vec())]);
    }

    #[test]
    fn truncated_batches_never_report_a_complete_scan() {
        let obj = object('a', "blob", 42);
        let err = read_metadata(&mut &b""[..], std::slice::from_ref(&obj)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        for input in [String::new(), format!("{} blob 42\nshort", obj.oid)] {
            let err = read_objects(&mut input.as_bytes(), &[&obj], &mut |_, _| {
                panic!("unexpected payload")
            })
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        }
    }
}
