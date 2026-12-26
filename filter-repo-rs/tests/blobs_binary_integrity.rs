use filter_repo_rs as fr;

mod common;
use common::*;

#[test]
fn literal_replacement_in_binary_data_preserves_surrounding_bytes() {
    let repo = init_repo();
    std::fs::write(repo.join("data"), b"\0\xffcurl_easy_\0tail").unwrap();
    assert_eq!(run_git(&repo, &["add", "data"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "binary"]).0, 0);
    let rules = repo.join(".git/rules");
    std::fs::write(&rules, b"curl_easy_==>sample_easy_\n").unwrap();
    run_tool_expect_success(&repo, |opts| opts.replace_text_file = Some(rules));
    assert_eq!(
        std::fs::read(repo.join("data")).unwrap(),
        b"\0\xffsample_easy_\0tail"
    );
}

#[test]
fn binary_not_modified_when_no_text_match() {
    let repo = init_repo();

    // Create a clearly binary file (contains NULs and non-UTF8 bytes)
    let bin_path = repo.join("bin.dat");
    let data: Vec<u8> = vec![0x00, 0xFF, 0x00, b'a', b'b', b'c', 0x00, 0x10, 0x9F];
    std::fs::write(&bin_path, &data).unwrap();
    run_git(&repo, &["add", "bin.dat"]);
    run_git(&repo, &["commit", "-m", "add binary file"]);

    // Record blob OID before rewriting
    let (_c1, oid_before, _e1) = run_git(&repo, &["rev-parse", "HEAD:bin.dat"]);
    let oid_before = oid_before.trim().to_string();

    // Replacement rules that do not occur in the binary payload
    let rules_file = repo.join("text_rules.txt");
    std::fs::write(&rules_file, "q==>X\nxyz==>XYZ\n").unwrap();

    let opts = fr::Options {
        replace_text_file: Some(rules_file),
        source: repo.clone(),
        target: repo.clone(),
        force: true,
        ..Default::default()
    };

    let result = fr::run(&opts);
    assert!(result.is_ok());

    // Record blob OID after rewriting; must be identical
    let (_c2, oid_after, _e2) = run_git(&repo, &["rev-parse", "HEAD:bin.dat"]);
    let oid_after = oid_after.trim().to_string();
    assert_eq!(
        oid_before, oid_after,
        "binary blob OID should be unchanged when no rules match"
    );
}
