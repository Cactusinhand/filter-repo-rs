//! Public calls that must keep working when the engine lives in another crate.
use filter_repo_rs::commit::{self, AuthorRewriter, MailmapRewriter};
use filter_repo_rs::filechange::{handle_file_change_line, HandleFileChangeOutcome};
use filter_repo_rs::message::{blob_regex, msg_regex, MessageReplacer, ShortHashMapper};
use filter_repo_rs::{FilterRepoResult, Options};
use std::fs;

#[test]
fn compatibility_entry_points_accept_original_types() {
    let _: fn(&Options) -> FilterRepoResult<()> = filter_repo_rs::run;
    let _: fn(&Options) -> FilterRepoResult<()> = filter_repo_rs::sanity::preflight;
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
