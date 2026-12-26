use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::git_objects::BlobSizeTracker;
use crate::git_session::GitRewriteSession;
use crate::gitutil::GitCapabilities;
use filter_repo_core::object_id::ObjectFormat;
use filter_repo_core::plan::{CommitRecords, ExportPolicy, OutputPolicy, SignatureWarning};
use filter_repo_core::ports::{BlobSizes, EventSink, HistorySource, RewriteSession};

/// fast-export may treat a misspelled revision as a path if a file has that
/// name, even with a final `--`. Validate the revision list without walking it.
pub(crate) fn validate_refs(source: &Path, refs: &[String]) -> io::Result<()> {
    if refs == ["--all"] {
        return Ok(());
    }
    let status = Command::new("git")
        .arg("-C")
        .arg(source)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["rev-list", "--max-count=0"])
        .args(refs)
        .arg("--")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(
            "ref validation failed: check that each --ref/--refs revision exists locally",
        ));
    }
    Ok(())
}

/// Transport details stay outside the path-free rewrite plan.
#[derive(Clone, Copy)]
pub(crate) struct GitSettings<'a> {
    pub source: &'a Path,
    pub target: &'a Path,
    pub caps: &'a GitCapabilities,
    pub stream_override: Option<&'a Path>,
}

pub(crate) struct GitHistory<'a> {
    git: GitSettings<'a>,
    export_defaults: crate::git_config::PackDefaults,
    import_defaults: crate::git_config::PackDefaults,
    marks_path: Option<PathBuf>,
    import_dir: Option<PathBuf>,
    import_format: Option<ObjectFormat>,
    policy: ExportPolicy,
    report_blob_ids: bool,
    refs: &'a [String],
    quiet: bool,
    warnings: crate::signatures::Warnings,
    inventory: Option<&'a crate::inventory::Inventory>,
}

impl HistorySource for GitHistory<'_> {
    fn count_blob_ids(&self) -> bool {
        self.report_blob_ids && self.policy.no_data
    }

    fn take_signature_warnings(&self) -> Vec<SignatureWarning> {
        self.warnings.take()
    }

    fn abbreviations(&self) -> Option<Box<dyn filter_repo_core::ports::AbbreviationLookup>> {
        if self.import_dir.is_none() || self.git.stream_override.is_some() {
            return None;
        }
        Some(Box::new(crate::git_objects::SourceAbbreviations::new(
            self.git.source,
        )))
    }

    fn validate_commit_records(
        &self,
        originals: &CommitRecords,
        links: &filter_repo_core::plan::ImportLinks,
        expected: usize,
        dry_run: bool,
    ) -> io::Result<()> {
        // A debug stream may contain synthetic objects with no source.
        if self.git.stream_override.is_some() {
            return Ok(());
        }
        if originals.len() != expected {
            return Err(io::Error::other(
                "missing original commit IDs in fast-export",
            ));
        }
        let reader = crate::git_reader::GitReader::detection(self.git.source);
        let mut metadata = reader.check_commit_metadata(originals)?;
        if metadata.merge_tag {
            self.warnings.record(SignatureWarning::EmbeddedMergeTags);
        }
        // Check every source commit, but only restore headers for surviving commits.
        metadata
            .change_ids
            .retain(|&index, _| originals.get(index).is_some_and(|(_, mark)| mark.is_some()));
        if !metadata.change_ids.is_empty() {
            if !(self.policy.mark_tags && self.git.caps.fast_export_mark_tags) {
                return Err(io::Error::other(
                    "preserving change-id headers requires git fast-export --mark-tags",
                ));
            }
            if dry_run {
                return Ok(());
            }
            let missing =
                || io::Error::other("missing isolated repository for change-id preservation");
            let staged = crate::git_reader::GitReader::detection(
                self.import_dir.as_deref().ok_or_else(missing)?,
            );
            staged.restore_change_ids(
                self.marks_path.as_deref().ok_or_else(missing)?,
                self.import_format.ok_or_else(missing)?,
                originals,
                links,
                metadata.change_ids,
            )?;
        }
        Ok(())
    }

    fn defer_tips(&self) -> bool {
        self.import_dir.is_some() && self.inventory.is_some_and(|i| i.many_refs())
    }
    fn tag_binding(
        &self,
        name: &[u8],
        oid: &[u8],
    ) -> io::Result<filter_repo_core::ports::TagBinding<'_>> {
        match self.inventory {
            Some(inventory) => inventory.tag_binding(name, oid),
            None => Ok(filter_repo_core::ports::TagBinding::Direct),
        }
    }

    fn tagged_blobs(&self) -> &[filter_repo_core::ports::TaggedBlob] {
        self.inventory
            .map(|v| v.blobs.as_slice())
            .unwrap_or_default()
    }
    fn open_tagged_blob(&self, id: &[u8], size: u64) -> io::Result<Box<dyn io::BufRead>> {
        crate::inventory::open_blob(self.git.source, id, size)
    }
    fn requires_done(&self) -> bool {
        self.git.stream_override.is_none()
    }

    fn parent_paths(
        &self,
        oid: &[u8],
        visit: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        crate::path_guard::visit_tree(self.git.source, oid, visit)
    }

    fn parent_entries(
        &self,
        oid: &[u8],
        visit: &mut dyn FnMut(filter_repo_core::ports::ParentEntry<'_>) -> io::Result<()>,
    ) -> io::Result<()> {
        crate::path_guard::visit_tree_entries(self.git.source, oid, visit)
    }

    fn visit_inherited_blobs(
        &self,
        ids: &std::collections::HashSet<Vec<u8>>,
        visit: &mut dyn FnMut(u64, &mut dyn io::BufRead) -> io::Result<()>,
    ) -> io::Result<()> {
        crate::git_reader::GitReader::detection(self.git.source).visit_inherited_blobs(ids, visit)
    }

    fn open(&self, dry_run: bool) -> io::Result<Box<dyn RewriteSession>> {
        let export = self.fast_export();
        let import = if dry_run {
            None
        } else {
            let path = self
                .marks_path
                .as_deref()
                .ok_or_else(|| io::Error::other("missing import marks path"))?;
            Some(self.fast_import(path))
        };
        let mut session = GitRewriteSession::open(export, import, self.warnings.clone())?;
        if let Some(format) = self
            .import_format
            .filter(|_| !self.policy.no_data && self.git.stream_override.is_none())
        {
            session.reuse_packed_objects(format);
        }
        Ok(Box::new(session))
    }

    fn blob_sizes<'a>(
        &self,
        max_size: Option<usize>,
        events: EventSink<'a>,
    ) -> Box<dyn BlobSizes + 'a> {
        Box::new(BlobSizeTracker::new(
            self.git.source,
            max_size,
            self.quiet,
            events,
        ))
    }
}

impl<'a> GitHistory<'a> {
    // Reject invalid command settings before any debug files are opened.
    pub fn prepare(
        git: GitSettings<'a>,
        policy: &ExportPolicy,
        refs: &'a [String],
        output: &OutputPolicy,
    ) -> io::Result<Self> {
        if let Some(stream) = git.stream_override {
            if !output.debug_mode {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    concat!(
                        "error: --fe_stream_override is gated behind debug mode. ",
                        "Set FRRS_DEBUG=1 or pass --debug-mode to access debug-only flags."
                    ),
                ));
            }
            if !stream.metadata().is_ok_and(|meta| meta.is_file())
                || std::fs::File::open(stream).is_err()
            {
                return Err(io::Error::other("cannot read --fe_stream_override file"));
            }
        } else {
            if (policy.reencode || policy.require_reencode)
                && !(policy.reencode && git.caps.fast_export_reencode)
            {
                return Err(io::Error::other(
                    "error: git fast-export lacks --reencode; need git >= 2.23.0",
                ));
            }
            if policy.require_mark_tags && !(policy.mark_tags && git.caps.fast_export_mark_tags) {
                return Err(io::Error::other(
                    "error: git fast-export lacks --mark-tags; need git >= 2.24.0",
                ));
            }
        }
        Ok(Self {
            git,
            export_defaults: Default::default(),
            import_defaults: Default::default(),
            marks_path: None,
            import_dir: None,
            import_format: None,
            policy: policy.clone(),
            report_blob_ids: false,
            refs,
            quiet: output.quiet,
            warnings: Default::default(),
            inventory: None,
        })
    }

    pub fn with_pack_defaults(mut self, same_repo: bool) -> Self {
        self.export_defaults = crate::git_config::PackDefaults::read(self.git.source);
        self.import_defaults = if same_repo {
            self.export_defaults
        } else {
            crate::git_config::PackDefaults::read(self.git.target)
        };
        self
    }

    /// Full dumps need replayable contents. Explicit ID-only exports and
    /// ID/size filters already reported zero exported payloads.
    pub fn reuse_blob_ids(&mut self, output: &OutputPolicy, filters_by_id: bool) {
        if !output.dump_streams || filters_by_id {
            self.report_blob_ids = !self.policy.no_data
                && !filters_by_id
                && (output.write_report || output.write_report_json);
            self.policy.no_data = true;
        }
    }

    /// Attach the current run's private marks file only when opening the stream.
    pub fn with_import(
        mut self,
        dir: Option<&Path>,
        format: ObjectFormat,
        inventory: Option<&'a crate::inventory::Inventory>,
    ) -> Self {
        self.import_format = dir.map(|_| format);
        self.inventory = inventory;
        self.import_dir = dir.map(Path::to_path_buf);
        // Before Git 2.24 an annotated tag could not refer to a raw blob
        // ID. Such exports need the contents and a blob mark.
        if !self.git.caps.fast_export_mark_tags
            && self.tagged_blobs().iter().any(|tag| tag.annotated)
        {
            self.policy.no_data = false;
        }
        self
    }

    pub fn with_marks(mut self, path: Option<PathBuf>) -> Self {
        self.marks_path = path;
        self
    }

    // An isolated fetch may contain objects the target has never seen.
    pub fn with_source(mut self, source: &'a Path, shared_objects: bool) -> Self {
        self.git.source = source;
        self.policy.no_data &= shared_objects;
        self
    }

    fn fast_export(&self) -> Command {
        let policy = &self.policy;
        // Test override: if provided, read a prebuilt stream from that file
        if let Some(stream_path) = self.git.stream_override {
            #[cfg(windows)]
            let mut cmd = {
                let mut cmd = Command::new("cmd");
                cmd.args(["/C", "type"]);
                cmd
            };
            #[cfg(not(windows))]
            let mut cmd = Command::new("cat");
            cmd.arg(stream_path);
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::null());
            return cmd;
        }
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.git.source);
        self.export_defaults
            .apply_read_limits(&mut cmd, policy.no_data);
        if policy.quotepath {
            cmd.arg("-c").arg("core.quotepath=false");
        }
        cmd.arg("fast-export")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1");
        cmd.args(self.refs);
        cmd.arg("--show-original-ids")
            .arg("--tag-of-filtered-object=rewrite")
            .arg("--fake-missing-tagger")
            .arg("--reference-excluded-parents")
            .arg("--use-done-feature");
        if policy.date_order {
            cmd.arg("--date-order");
        }
        if policy.no_data {
            cmd.arg("--no-data");
        }
        if policy.reencode {
            cmd.arg("--reencode=yes");
        }
        if policy.mark_tags && self.git.caps.fast_export_mark_tags {
            cmd.arg("--mark-tags");
        }
        cmd.stdout(Stdio::piped());
        crate::signatures::configure(&mut cmd, &self.warnings);
        cmd
    }

    fn fast_import(&self, marks_path: &Path) -> Command {
        let mut cmd = Command::new("git");
        cmd.arg("-C").arg(self.git.target);
        self.import_defaults
            .apply_read_limits(&mut cmd, self.policy.no_data);
        // Config overrides must precede subcommand
        cmd.arg("-c").arg("core.ignorecase=false");
        if let Some(dir) = &self.import_dir {
            cmd.env("GIT_DIR", dir).env("GIT_NO_REPLACE_OBJECTS", "1");
        }
        cmd.arg("fast-import");
        cmd.arg("--force").arg("--quiet");
        if self.git.caps.fast_export_anonymize_map {
            cmd.arg("--date-format=raw-permissive");
        }
        let mut export_marks = OsString::from("--export-marks=");
        export_marks.push(marks_path);
        cmd.arg(export_marks);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        crate::gitutil::diagnostic::capture(&mut cmd);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(caps: &GitCapabilities) -> GitSettings<'_> {
        GitSettings {
            source: Path::new("source"),
            target: Path::new("target"),
            caps,
            stream_override: None,
        }
    }

    fn export(policy: &ExportPolicy, caps: &GitCapabilities) -> io::Result<Command> {
        Ok(GitHistory::prepare(
            git(caps),
            policy,
            &["--all".into()],
            &OutputPolicy::default(),
        )?
        .fast_export())
    }

    fn has_arg(command: &Command, name: &str) -> bool {
        command.get_args().any(|arg| arg == name)
    }

    #[test]
    fn fast_export_skips_flags_without_capability() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            fast_export_mark_tags: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            mark_tags: true,
            ..Default::default()
        };
        let cmd = export(&policy, &caps).unwrap();
        assert!(!has_arg(&cmd, "--reencode=yes"));
        assert!(!has_arg(&cmd, "--mark-tags"));
    }

    #[test]
    fn legacy_exporters_need_data_for_annotated_blob_targets_only() {
        let policy = ExportPolicy {
            no_data: true,
            ..Default::default()
        };
        for (supports_marks, annotated, ids_only) in [
            (true, true, true),
            (false, false, true),
            (false, true, false),
        ] {
            let caps = GitCapabilities {
                fast_export_mark_tags: supports_marks,
                ..Default::default()
            };
            let mut inventory = crate::inventory::Inventory::default();
            inventory.blobs.push(filter_repo_core::ports::TaggedBlob {
                name: b"refs/tags/release".to_vec(),
                oid: vec![b'a'; 40],
                size: 0,
                annotated,
                shared: true,
            });
            let command = GitHistory::prepare(
                git(&caps),
                &policy,
                &["--all".into()],
                &OutputPolicy::default(),
            )
            .unwrap()
            .with_import(None, ObjectFormat::Sha1, Some(&inventory))
            .fast_export();
            assert_eq!(has_arg(&command, "--no-data"), ids_only);
        }
    }

    #[test]
    fn fast_export_errors_when_mark_tags_requested_without_support() {
        let caps = GitCapabilities {
            fast_export_mark_tags: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            mark_tags: true,
            require_mark_tags: true,
            ..Default::default()
        };
        let err = export(&policy, &caps).unwrap_err();
        assert!(err.to_string().contains("git >= 2.24.0"), "{err}");
    }

    #[test]
    fn fast_export_errors_when_reencode_requested_without_support() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            ..Default::default()
        };
        let policy = ExportPolicy {
            reencode: true,
            require_reencode: true,
            ..Default::default()
        };
        let err = export(&policy, &caps).unwrap_err();
        assert!(err.to_string().contains("git >= 2.23.0"), "{err}");
    }

    #[test]
    fn stream_override_requires_debug_and_bypasses_git_export_checks() {
        let caps = GitCapabilities {
            fast_export_reencode: false,
            ..Default::default()
        };
        let input = tempfile::NamedTempFile::new().unwrap();
        let transport = GitSettings {
            stream_override: Some(input.path()),
            ..git(&caps)
        };
        let policy = ExportPolicy {
            reencode: true,
            ..Default::default()
        };
        let prepare = |debug_mode| {
            GitHistory::prepare(
                transport,
                &policy,
                &[],
                &OutputPolicy {
                    debug_mode,
                    ..Default::default()
                },
            )
        };
        assert!(matches!(prepare(false), Err(e) if e.kind()==io::ErrorKind::PermissionDenied));
        let export = prepare(true).unwrap().fast_export();
        assert!(export.get_args().any(|arg| arg == input.path()));
        assert!(!has_arg(&export, "fast-export"));
    }

    #[test]
    fn fast_import_respects_raw_permissive_capability() {
        let refs = ["refs/heads/a".into(), "refs/heads/b".into()];
        let policy = ExportPolicy::default();
        let marks = Path::new("resolved-target")
            .join("filter-repo")
            .join("unique")
            .join("target-marks");
        for enabled in [true, false] {
            let caps = GitCapabilities {
                fast_export_anonymize_map: enabled,
                ..Default::default()
            };
            let history = GitHistory::prepare(git(&caps), &policy, &refs, &OutputPolicy::default())
                .unwrap()
                .with_marks(Some(marks.clone()));
            let export = history.fast_export();
            assert!(has_arg(&export, "source"));
            for name in &refs {
                assert!(has_arg(&export, name));
            }
            let import = history.fast_import(history.marks_path.as_deref().unwrap());
            assert!(has_arg(&import, "target"));
            assert_eq!(has_arg(&import, "--date-format=raw-permissive"), enabled);
            assert!(has_arg(
                &import,
                &format!("--export-marks={}", marks.display())
            ));
        }
    }
}
