//! Public calls that must keep working when the engine lives in another crate.
mod common;

use filter_repo_rs::commit::{self, AuthorRewriter, MailmapRewriter};
use filter_repo_rs::detect::{DetectionKind, DetectionReport};
use filter_repo_rs::filechange::{handle_file_change_line, HandleFileChangeOutcome};
use filter_repo_rs::message::{blob_regex, msg_regex, MessageReplacer, ShortHashMapper};
use filter_repo_rs::{FilterRepoResult, Options, ValidatedRewritePlan};
use std::fs;

#[test]
fn compatibility_entry_points_accept_original_types() {
    let _: fn() -> FilterRepoResult<Options> = filter_repo_rs::opts::parse_args;
    let _: fn(&Options) -> FilterRepoResult<()> = filter_repo_rs::run;
    let _: fn(&Options) -> FilterRepoResult<()> = filter_repo_rs::sanity::preflight;
    let _: fn(&Options) -> FilterRepoResult<ValidatedRewritePlan> = Options::validated_rewrite_plan;
    let _: fn(&Options) -> FilterRepoResult<DetectionReport> =
        filter_repo_rs::detect::generate_report;
    let _: fn(&DetectionReport) -> usize = |report| {
        report
            .detections
            .iter()
            .filter(|detection| detection.kind() == DetectionKind::Blob)
            .count()
    };
    let opts = Options {
        path_renames: vec![(b"old".to_vec(), b"new".to_vec())],
        ..Default::default()
    };
    let change: HandleFileChangeOutcome = handle_file_change_line(b"D old\n", &opts).unwrap();
    assert_eq!(change.line.unwrap(), b"D new\n");
    assert_eq!(commit::parse_mark_number(b"mark :42\n"), Some(42));
    assert!(commit::should_keep_commit(
        true,
        None,
        Some(1),
        0,
        false,
        false,
        &opts
    ));
}

#[test]
fn options_literal_from_1_2_still_compiles_and_defaults_to_deletion() {
    use filter_repo_rs::opts::{CleanupMode, PruneMode};

    // The published 1.2.0 type allowed callers to supply every field.
    // Keep this exhaustive so that adding even a private field fails the build.
    let options = Options {
        source: ".".into(),
        target: ".".into(),
        refs: vec!["--all".into()],
        date_order: false,
        no_data: false,
        quiet: false,
        reset: true,
        replace_message_file: None,
        replace_text_file: None,
        mailmap_file: None,
        author_rewrite_file: None,
        committer_rewrite_file: None,
        email_rewrite_file: None,
        paths: Vec::new(),
        invert_paths: false,
        path_globs: Vec::new(),
        path_regexes: Vec::new(),
        path_renames: Vec::new(),
        tag_rename: None,
        branch_rename: None,
        max_blob_size: Some(5),
        strip_blobs_with_ids: None,
        write_report: false,
        write_report_json: false,
        dump_streams: false,
        path_compat_policy: Default::default(),
        cleanup: CleanupMode::None,
        reencode: true,
        reencode_requested: None,
        quotepath: true,
        mark_tags: true,
        mark_tags_requested: None,
        fe_stream_override: None,
        force: false,
        enforce_sanity: true,
        dry_run: false,
        preview_json: false,
        detect_secrets: false,
        detect_patterns: Vec::new(),
        partial: false,
        sensitive: false,
        no_fetch: false,
        backup: false,
        backup_path: None,
        mode: filter_repo_rs::Mode::Filter,
        analyze: Default::default(),
        debug_mode: false,
        git_caps: Default::default(),
        prune_empty: PruneMode::Auto,
        prune_degenerate: PruneMode::Auto,
        no_ff: false,
        date_shift: None,
        date_set: None,
    };
    let plan = options.validated_rewrite_plan().unwrap();
    assert_eq!(plan.as_plan().blob_policy.max_size, Some(5));
    assert!(!plan.as_plan().blob_policy.keep_last_small_blob);
}

#[test]
fn validated_plan_compiles_rule_files_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let rules = dir.path().join("message-rules");
    std::fs::write(&rules, b"regex:[==>broken\n").unwrap();
    let options = Options {
        replace_message_file: Some(rules),
        ..Options::default()
    };

    assert!(matches!(
        options.validated_rewrite_plan(),
        Err(filter_repo_rs::FilterRepoError::InvalidOptions(_))
    ));
}

#[test]
fn invalid_strip_lists_are_rejected_without_probing_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ids");
    let options = Options {
        source: dir.path().join("no-repository"),
        strip_blobs_with_ids: Some(path.clone()),
        ..Options::default()
    };
    for invalid in ["private-rule-data".to_owned(), "a".repeat(64)] {
        fs::write(&path, format!("# ids\n{}\n{invalid}\n", "b".repeat(40))).unwrap();
        let Err(filter_repo_rs::FilterRepoError::InvalidOptions(reason)) =
            options.validated_rewrite_plan()
        else {
            panic!("invalid strip list passed plan validation");
        };
        assert!(reason.contains("--strip-blobs-with-ids") && reason.contains("line 3"));
        assert!(!reason.contains(&invalid));
    }
    fs::write(&path, "b".repeat(64)).unwrap();
    assert!(options.validated_rewrite_plan().is_ok());
}

#[test]
fn validation_resolves_supplied_git_capabilities_without_mutating_options() {
    use filter_repo_rs::gitutil::GitCapabilities;
    let caps = GitCapabilities {
        fast_export_mark_tags: false,
        fast_export_reencode: false,
        ..GitCapabilities::default()
    };
    let mut direct = Options {
        git_caps: caps.clone(),
        ..Options::default()
    };
    let mut resolved = Options::default();
    resolved.apply_git_capabilities(caps).unwrap();
    let plan = direct.validated_rewrite_plan().unwrap();
    assert_eq!(plan.export.reencode, resolved.reencode);
    assert_eq!(plan.export.mark_tags, resolved.mark_tags);
    assert!(direct.reencode && direct.mark_tags);
    direct.mark_tags_requested = Some(true);
    assert!(direct.validated_rewrite_plan().is_err());
    direct.mark_tags_requested = None;
    direct.reencode_requested = Some(true);
    assert!(direct.validated_rewrite_plan().is_err());
    direct.reencode_requested = None;
    direct.sensitive = true;
    direct.git_caps.cat_file_batch_command = false;
    assert!(direct.validated_rewrite_plan().is_err());
}

#[test]
fn a_library_plan_rejects_an_ungated_stream_override_and_invalid_revision_bytes() {
    for options in [
        Options {
            fe_stream_override: Some("raw.stream".into()),
            ..Options::default()
        },
        Options {
            refs: vec!["refs/heads/main\0".into()],
            ..Options::default()
        },
    ] {
        assert!(matches!(
            options.validated_rewrite_plan(),
            Err(filter_repo_rs::FilterRepoError::InvalidOptions(_))
        ));
    }
}

#[test]
fn library_run_rejects_non_repository_relative_paths_before_writing() {
    let repo = &common::init_repo();
    let before = common::run_git(repo, &["show-ref", "--head"]).1;
    assert!(!before.is_empty());
    for path in [
        "./keep",
        "/keep",
        "dir/../keep",
        r"\keep",
        r"\\host\share",
        "dir\0file",
    ] {
        let opts = Options {
            source: repo.to_path_buf(),
            target: repo.to_path_buf(),
            paths: vec![path.as_bytes().to_vec()],
            quiet: true,
            ..Default::default()
        };
        assert!(opts.validated_rewrite_plan().is_err(), "accepted {path:?}");
        assert!(matches!(
            filter_repo_rs::run(&opts),
            Err(filter_repo_rs::FilterRepoError::InvalidOptions(_))
        ));
        assert_eq!(common::run_git(repo, &["show-ref", "--head"]).1, before);
        assert!(!repo.join(".git/filter-repo").exists());
    }
}

#[test]
fn library_validates_globs_and_both_rename_prefixes_after_normalization() {
    let mut opts = Options {
        path_globs: vec![br"\docs\*".to_vec()],
        ..Default::default()
    };
    assert!(opts.validated_rewrite_plan().is_err());
    opts.path_globs.clear();
    for (old, new) in [(r"\docs", "dst"), ("src", r"\dst"), (r"src\", "src/")] {
        opts.path_renames = vec![(old.as_bytes().to_vec(), new.as_bytes().to_vec())];
        assert!(opts.validated_rewrite_plan().is_err(), "{old:?} -> {new:?}");
    }
    opts.paths = vec![b"src\\\xff".to_vec()];
    opts.path_renames = vec![(br"src\".to_vec(), Vec::new())];
    let plan = opts.validated_rewrite_plan().unwrap();
    assert!(plan.path_policy.matches(b"src/\xff.txt"));
    assert_eq!(
        plan.path_policy.rewrite(b"src/\xff.txt".to_vec()),
        b"\xff.txt"
    );
    opts.paths.clear();
    let change = handle_file_change_line(b"D src/file\n", &opts).unwrap();
    assert_eq!(change.line.unwrap(), b"D file\n");
}

#[test]
fn file_rules_preserve_owned_fields_and_inherent_methods() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules");
    fs::write(&path, b"a==>b\nb==>c\nx==>y\n").unwrap();
    let mut literal = MessageReplacer::from_file(&path).unwrap();
    assert!(MessageReplacer::would_change(&literal, b"a"));
    assert_eq!(literal.apply(b"a".to_vec()), b"c");
    literal.pairs[1].1 = b"changed".to_vec();
    assert_eq!(
        literal.apply_with_change(b"a".to_vec()),
        (b"changed".to_vec(), true)
    );
    let MessageReplacer { pairs, .. } = literal;
    assert_eq!(pairs.len(), 3);
    assert!(blob_regex::RegexReplacer::from_file(&path)
        .unwrap()
        .is_none());

    fs::write(&path, b"regex:(id)-([0-9]+)==>$2:$1\n").unwrap();
    let msg_regex::RegexReplacer { rules } =
        msg_regex::RegexReplacer::from_file(&path).unwrap().unwrap();
    let blob = blob_regex::RegexReplacer { rules };
    assert_eq!(
        blob.apply_regex_with_change(b"id-7".to_vec()),
        (b"7:id".to_vec(), true)
    );
    assert_eq!(
        msg_regex::RegexReplacer { rules: blob.rules }.apply_regex(b"id-8".to_vec()),
        b"8:id"
    );
}

#[test]
fn editing_public_pairs_invalidates_cached_drafts_and_ordered_matchers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules");
    for header in [
        "# Auto-generated by filter-repo-rs --detect-secrets\n",
        "# filter-repo-rs: redact-overlaps-v1\n",
        "second==>2\nthird==>3\n",
    ] {
        fs::write(&path, format!("{header}FAKE==>***REMOVED***\n")).unwrap();
        let mut rules = MessageReplacer::from_file(&path).unwrap();
        let original = rules.clone();
        rules.pairs.last_mut().unwrap().1 = b"custom".to_vec();
        assert_eq!(rules.apply(b"FAKE".to_vec()), b"custom");
        rules.pairs.last_mut().unwrap().0 = b"NEXT".to_vec();
        assert!(!rules.would_change(b"FAKE"));
        assert!(rules.would_change(b"NEXT"));
        assert_eq!(rules.apply(b"NEXT".to_vec()), b"custom");
        rules.pairs.clear();
        assert_eq!(
            rules.apply_with_change(b"FAKE".to_vec()),
            (b"FAKE".to_vec(), false)
        );
        rules.pairs.push((b"new".to_vec(), b"value".to_vec()));
        assert_eq!(rules.apply(b"new".to_vec()), b"value");
        assert_eq!(original.apply(b"FAKE".to_vec()), b"***REMOVED***");
    }
}

#[test]
fn a_reviewed_subset_of_a_draft_still_redacts_overlaps_simultaneously() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules");
    fs::write(
        &path,
        b"# filter-repo-rs: redact-overlaps-v1\nABC\nBCD\nKEEP\n",
    )
    .unwrap();
    let mut rules = MessageReplacer::from_file(&path).unwrap();
    rules.pairs.pop();
    assert_eq!(rules.apply(b"KEEP ABCD".to_vec()), b"KEEP ***REMOVED***");
}

#[test]
fn hash_mapper_and_identity_files_keep_their_original_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(ShortHashMapper::from_debug_dir(root).unwrap().is_none());
    let old = "a".repeat(40);
    let new = "b".repeat(40);
    fs::write(root.join("commit-map"), format!("{old} {new}\n")).unwrap();
    let mut mapper = ShortHashMapper::from_debug_dir(root).unwrap().unwrap();
    assert_eq!(mapper.rewrite(b"aaaaaaa".to_vec()), b"bbbbbbb");
    mapper.update_mapping(old.as_bytes(), "c".repeat(40).as_bytes());
    assert_eq!(mapper.rewrite(b"aaaaaaa".to_vec()), b"ccccccc");

    let file = root.join("rules");
    fs::write(&file, b"Before==>After\n").unwrap();
    let author = AuthorRewriter::from_file(&file).unwrap();
    let line = b"author Before <old@example.org> 42 +0000\n";
    let expected = b"author After <old@example.org> 42 +0000\n";
    assert_eq!(commit::rewrite_author_line(line, Some(&author)), expected);
    let from_reader = AuthorRewriter::from_reader(&b"Before==>After\n"[..]).unwrap();
    assert_eq!(from_reader.rewrite(line), expected);
    fs::write(&file, b"Name <new@example.org> <old@example.org>\n").unwrap();
    let mailmap = MailmapRewriter::from_file(file).unwrap();
    assert_eq!(
        commit::rewrite_mailmap_line(line, Some(&mailmap)),
        b"author Name <new@example.org> 42 +0000\n"
    );
    let value = filter_repo_rs::benchmark_rewrite_commit_identity_line_cow(
        line,
        &Options::default(),
        Some(&author),
        None,
        None,
        Some(&mailmap),
    );
    assert_eq!(value.as_ref(), mailmap.rewrite_line(line));
}

#[test]
fn commit_data_preserves_original_bytes_and_reframes_ordered_replacements() {
    use std::io::BufReader;
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rules");
    fs::write(&file, b"git==>tool\nregex:tool==>program\n").unwrap();
    let literal = Some(MessageReplacer::from_file(&file).unwrap());
    let regex = msg_regex::RegexReplacer::from_file(&file).unwrap();
    let mut child = Command::new("git")
        .arg("--version")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut original = Vec::new();
    let mut output = Vec::new();
    let result = commit::handle_commit_data(
        b"data 3\n",
        &mut reader,
        Some(&mut original),
        &mut output,
        &literal,
        regex.as_ref(),
        None,
    );
    assert!(child.wait().unwrap().success());
    result.unwrap();
    assert_eq!(original, b"git");
    assert_eq!(output, b"data 7\nprogram");
}
