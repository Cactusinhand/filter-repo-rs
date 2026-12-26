mod common;
use common::fake_secrets;
use common::*;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Output {
    let start = Instant::now();
    loop {
        if child
            .try_wait()
            .expect("poll detect-secrets child process")
            .is_some()
        {
            return child
                .wait_with_output()
                .expect("collect detect-secrets child output");
        }

        if start.elapsed() >= timeout {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .expect("collect timed-out detect-secrets output");
            panic!(
                "detect-secrets timed out after {:?}\nstdout:\n{}\nstderr:\n{}",
                timeout,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        thread::sleep(Duration::from_millis(50));
    }
}

fn import_many_plain_text_blobs(repo: &Path, count: usize) {
    let branch = current_branch(repo);
    let (code, parent, stderr) = run_git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(code, 0, "git rev-parse HEAD failed: {stderr}");
    let parent = parent.trim();
    let mut stream = Vec::new();
    for idx in 0..count {
        let contents = format!("plain historical text object {idx:05}\n");
        writeln!(&mut stream, "blob").expect("write fast-import blob command");
        writeln!(&mut stream, "mark :{}", idx + 1).expect("write fast-import mark");
        writeln!(&mut stream, "data {}", contents.len()).expect("write fast-import data size");
        stream.extend_from_slice(contents.as_bytes());
    }

    let message = "add many plain text blobs\n";
    writeln!(&mut stream, "commit refs/heads/{branch}").expect("write fast-import commit");
    writeln!(
        &mut stream,
        "committer A U Thor <a.u.thor@example.com> 0 +0000"
    )
    .expect("write fast-import committer");
    writeln!(&mut stream, "data {}", message.len()).expect("write fast-import message size");
    stream.extend_from_slice(message.as_bytes());
    writeln!(&mut stream, "from {parent}").expect("write fast-import parent");
    for idx in 0..count {
        writeln!(&mut stream, "M 100644 :{} objects/{idx:05}.txt", idx + 1)
            .expect("write fast-import filemodify");
    }

    let mut child = std::process::Command::new("git")
        .current_dir(repo)
        .arg("fast-import")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git fast-import");
    let write_result = child
        .stdin
        .take()
        .expect("open git fast-import stdin")
        .write_all(&stream);
    let output = child.wait_with_output().expect("run git fast-import");
    assert!(
        write_result.is_ok(),
        "write git fast-import stream failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        write_result.err(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "git fast-import failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn find_git_on_path() -> String {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
        })
        .expect("git should be on PATH")
        .to_string_lossy()
        .into_owned()
}

#[cfg(unix)]
fn prepend_path(command: &mut std::process::Command, dir: &Path) {
    let current_path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(&current_path));
    command.env("PATH", std::env::join_paths(paths).expect("join PATH"));
}

#[cfg(unix)]
fn write_cat_file_stderr_flood_git(repo: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = repo.join("fake-git-bin");
    std::fs::create_dir_all(&bin_dir).expect("create fake git dir");
    let git_path = bin_dir.join("git");
    let script = r#"#!/bin/sh
saw_cat_file=0
for arg in "$@"; do
  if [ "$arg" = "cat-file" ]; then
    saw_cat_file=1
  fi
  case "$arg" in
    --batch-check=*)
      if [ "$saw_cat_file" = "1" ]; then
        i=0
        while [ "$i" -lt 5000 ]; do
          printf 'cat-file stderr flood %05d 0123456789abcdef0123456789abcdef\n' "$i" >&2
          i=$((i + 1))
        done
        exit 1
      fi
      ;;
  esac
done
exec "$FRRS_REAL_GIT" "$@"
"#;
    std::fs::write(&git_path, script).expect("write fake git");
    let mut perms = std::fs::metadata(&git_path)
        .expect("fake git metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&git_path, perms).expect("make fake git executable");
    bin_dir
}

#[cfg(unix)]
fn write_cat_file_batch_stderr_flood_git(repo: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = repo.join("fake-git-bin");
    std::fs::create_dir_all(&bin_dir).expect("create fake git dir");
    let git_path = bin_dir.join("git");
    let script = r#"#!/bin/sh
saw_cat_file=0
saw_batch=0
for arg in "$@"; do
  if [ "$arg" = "cat-file" ]; then
    saw_cat_file=1
  fi
  if [ "$arg" = "--batch" ]; then
    saw_batch=1
  fi
done
if [ "$saw_cat_file" = "1" ] && [ "$saw_batch" = "1" ]; then
  i=0
  while [ "$i" -lt 5000 ]; do
    printf 'cat-file batch stderr flood %05d 0123456789abcdef0123456789abcdef\n' "$i" >&2
    i=$((i + 1))
  done
  exit 1
fi
exec "$FRRS_REAL_GIT" "$@"
"#;
    std::fs::write(&git_path, script).expect("write fake git");
    let mut perms = std::fs::metadata(&git_path)
        .expect("fake git metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&git_path, perms).expect("make fake git executable");
    bin_dir
}

#[test]
fn detect_secrets_dry_run_writes_draft_file() {
    let repo = init_repo();
    let aws_access_key_id = fake_secrets::aws_access_key_id();
    let super_secret = fake_secrets::super_secret_123();

    write_file(
        &repo,
        "app.env",
        &format!("AWS_ACCESS_KEY_ID={aws_access_key_id}\npassword={super_secret}\n"),
    );
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "add secret-like values"]);

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets mode");

    assert!(
        output.status.success(),
        "detect-secrets dry-run should succeed"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("potential secret"),
        "expected detection summary in stdout: {}",
        stdout
    );

    let rules = repo.join("detected-secrets.txt");
    assert!(rules.exists(), "detected-secrets.txt should be generated");
    let content = std::fs::read_to_string(&rules).expect("read detected-secrets.txt");
    assert!(
        content.contains(&fake_secrets::removed_rule(&aws_access_key_id)),
        "draft should include aws access key rule: {}",
        content
    );
}

#[test]
fn detect_secrets_reports_zero_when_no_matches() {
    let repo = init_repo();

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets mode on clean repo");

    assert!(
        output.status.success(),
        "detect-secrets on clean repo should succeed"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("0 potential secrets"),
        "expected zero summary in stdout: {}",
        stdout
    );
}

#[test]
fn detect_secrets_handles_many_reachable_objects_without_cat_file_pipe_deadlock() {
    let repo = init_repo();

    import_many_plain_text_blobs(&repo, 5000);

    let child = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn detect-secrets mode");
    let output = wait_with_timeout(child, Duration::from_secs(15));

    assert!(
        output.status.success(),
        "detect-secrets should succeed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("0 potential secrets"),
        "expected zero summary in stdout: {}",
        stdout
    );
}

#[cfg(unix)]
#[test]
fn detect_secrets_drains_cat_file_stderr_when_batch_check_fails() {
    let repo = init_repo();
    let fake_git_dir = write_cat_file_stderr_flood_git(&repo);
    let mut command = cli_command();
    command
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .env("FRRS_REAL_GIT", find_git_on_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prepend_path(&mut command, &fake_git_dir);

    let child = command.spawn().expect("spawn detect-secrets mode");
    let output = wait_with_timeout(child, Duration::from_secs(10));

    assert!(
        !output.status.success(),
        "fake git cat-file failure should make detect-secrets fail\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to collect blob candidates for secret detection"),
        "expected collect-stage error in stderr: {}",
        stderr
    );
}

#[cfg(unix)]
#[test]
fn detect_secrets_drains_cat_file_stderr_when_batch_scan_fails() {
    let repo = init_repo();
    let fake_git_dir = write_cat_file_batch_stderr_flood_git(&repo);
    let mut command = cli_command();
    command
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .env("FRRS_REAL_GIT", find_git_on_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    prepend_path(&mut command, &fake_git_dir);

    let child = command.spawn().expect("spawn detect-secrets mode");
    let output = wait_with_timeout(child, Duration::from_secs(10));

    assert!(
        !output.status.success(),
        "fake git cat-file --batch failure should make detect-secrets fail\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to scan blob candidates for secrets"),
        "expected scan-stage error in stderr: {}",
        stderr
    );
}

#[cfg(unix)]
#[test]
fn truncated_batch_preserves_the_existing_detection_draft() {
    use std::os::unix::fs::PermissionsExt;

    let repo = init_repo();
    let draft = repo.join("detected-secrets.txt");
    std::fs::write(&draft, "previous review\n").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let git = bin.path().join("git");
    std::fs::write(
        &git,
        r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--batch" ]; then
    cat >/dev/null
    exit 0
  fi
done
exec "$FRRS_REAL_GIT" "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = cli_command();
    cmd.args(["--detect-secrets", "--dry-run"])
        .current_dir(&repo)
        .env("FRRS_REAL_GIT", find_git_on_path());
    prepend_path(&mut cmd, bin.path());
    let out = cmd.output().unwrap();
    assert!(
        !out.status.success(),
        "truncated object stream was accepted"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed to scan blob candidates"));
    assert!(out.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(draft).unwrap(), "previous review\n");
}

#[test]
fn detect_secrets_supports_custom_detect_pattern() {
    let repo = init_repo();
    let custom_secret = fake_secrets::custom_secret_2026();

    write_file(&repo, "custom.txt", &format!("internal={custom_secret}\n"));
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "add custom secret token"]);

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--detect-pattern")
        .arg(r"ZZZ-CUSTOM-SECRET-[0-9]{4}")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets with custom pattern");

    assert!(
        output.status.success(),
        "detect-secrets custom pattern should succeed"
    );

    let rules = repo.join("detected-secrets.txt");
    assert!(
        rules.exists(),
        "detected-secrets.txt should be generated for custom pattern"
    );
    let content = std::fs::read_to_string(&rules).expect("read detected-secrets.txt");
    assert!(
        content.contains(&fake_secrets::removed_rule(&custom_secret)),
        "draft should include custom-pattern match: {}",
        content
    );
}

#[test]
fn detect_secrets_detects_openai_api_key() {
    let repo = init_repo();
    let openai_api_key = fake_secrets::openai_api_key();

    write_file(
        &repo,
        "config.py",
        &format!("OPENAI_API_KEY={openai_api_key}\n"),
    );
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "add openai key"]);

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets mode");

    assert!(output.status.success(), "detect-secrets should succeed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("potential secret"),
        "expected detection summary in stdout: {}",
        stdout
    );

    let rules = repo.join("detected-secrets.txt");
    let content = std::fs::read_to_string(&rules).expect("read detected-secrets.txt");
    assert!(
        content.contains(&fake_secrets::removed_rule(&openai_api_key)),
        "draft should include openai api key rule: {}",
        content
    );
}

#[test]
fn detect_secrets_detects_additional_common_patterns() {
    let repo = init_repo();
    let aws_secret_access_key = fake_secrets::aws_secret_access_key();
    let google_api_key = fake_secrets::google_api_key();
    let gitlab_token = fake_secrets::gitlab_token();
    let npm_token = fake_secrets::npm_token();
    let slack_webhook = fake_secrets::slack_webhook_url();
    let stripe_secret = fake_secrets::stripe_live_secret();
    let tokens_env = format!(
        "AWS_SECRET_ACCESS_KEY={aws_secret_access_key}\n\
GOOGLE_API_KEY={google_api_key}\n\
GITLAB_TOKEN={gitlab_token}\n\
NPM_TOKEN={npm_token}\n\
SLACK_WEBHOOK={}\n\
STRIPE_SECRET={}\n",
        slack_webhook, stripe_secret
    );

    write_file(&repo, "tokens.env", &tokens_env);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "add additional tokens"]);

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets mode");

    assert!(output.status.success(), "detect-secrets should succeed");

    let rules = repo.join("detected-secrets.txt");
    let content = std::fs::read_to_string(&rules).expect("read detected-secrets.txt");
    assert!(
        content.contains(&fake_secrets::removed_rule(&aws_secret_access_key)),
        "draft should include aws secret access key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&google_api_key)),
        "draft should include google api key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&gitlab_token)),
        "draft should include gitlab pat: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&npm_token)),
        "draft should include npm token: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&slack_webhook)),
        "draft should include slack webhook url: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&stripe_secret)),
        "draft should include stripe secret key: {}",
        content
    );
}

#[test]
fn detect_secrets_detects_llm_vendor_keys() {
    let repo = init_repo();
    let google_api_key = fake_secrets::google_api_key();
    let anthropic_api_key = fake_secrets::anthropic_api_key();
    let xai_api_key = fake_secrets::xai_api_key();
    let deepseek_api_key = fake_secrets::deepseek_api_key();
    let zai_api_key = fake_secrets::zai_api_key();
    let minimax_api_key = fake_secrets::minimax_api_key();
    let moonshot_api_key = fake_secrets::moonshot_api_key();
    let qwen_api_key = fake_secrets::qwen_api_key();

    write_file(
        &repo,
        "llm.env",
        &format!(
            "GEMINI_API_KEY={google_api_key}\n\
ANTHROPIC_API_KEY={anthropic_api_key}\n\
XAI_API_KEY={xai_api_key}\n\
DEEPSEEK_API_KEY={deepseek_api_key}\n\
GLM_API_KEY={zai_api_key}\n\
MINIMAX_API_KEY={minimax_api_key}\n\
KIMI_API_KEY={moonshot_api_key}\n\
QWEN_API_KEY={qwen_api_key}\n"
        ),
    );
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "add llm keys"]);

    let output = cli_command()
        .arg("--detect-secrets")
        .arg("--dry-run")
        .current_dir(&repo)
        .output()
        .expect("run detect-secrets mode");

    assert!(output.status.success(), "detect-secrets should succeed");

    let rules = repo.join("detected-secrets.txt");
    let content = std::fs::read_to_string(&rules).expect("read detected-secrets.txt");
    assert!(
        content.contains(&fake_secrets::removed_rule(&google_api_key)),
        "draft should include gemini/google api key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&anthropic_api_key)),
        "draft should include anthropic key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&xai_api_key)),
        "draft should include xai key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&deepseek_api_key)),
        "draft should include deepseek key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&zai_api_key)),
        "draft should include glm(z.ai) key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&minimax_api_key)),
        "draft should include minimax key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&moonshot_api_key)),
        "draft should include kimi key: {}",
        content
    );
    assert!(
        content.contains(&fake_secrets::removed_rule(&qwen_api_key)),
        "draft should include qwen key: {}",
        content
    );
}

#[test]
fn detect_never_replaces_a_reviewed_draft_or_a_tracked_path() {
    let repo = init_repo();
    let path = repo.join("detected-secrets.txt");
    let marker = b"review-in-progress\n";
    std::fs::write(&path, marker).unwrap();
    for stage in ["untracked", "tracked", "tracked but deleted locally"] {
        if stage == "tracked" {
            assert_eq!(run_git(&repo, &["add", "detected-secrets.txt"]).0, 0);
            assert_eq!(
                run_git(&repo, &["commit", "-qm", "track existing draft"]).0,
                0
            );
        } else if stage == "tracked but deleted locally" {
            std::fs::remove_file(&path).unwrap();
        }
        let result = cli_command()
            .current_dir(&repo)
            .args(["--detect-secrets", "--dry-run", "--force"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{stage}: {result:?}");
        assert!(result.stdout.is_empty());
        let err = String::from_utf8_lossy(&result.stderr);
        assert!(err.contains("detected-secrets.txt"), "{err}");
        assert!(!err.contains("review-in-progress"));
        if stage == "tracked but deleted locally" {
            assert!(!path.exists());
        } else {
            assert_eq!(std::fs::read(&path).unwrap(), marker);
        }
    }
}

#[cfg(unix)]
#[test]
fn detect_refuses_links_and_publishes_a_private_draft_once() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let repo = init_repo();
    let path = repo.join("detected-secrets.txt");
    // Hard links require the same filesystem, even when TMPDIR is a
    // separate mount. Keep the sentinel outside the repository.
    let outside = tempfile::tempdir_in(repo.parent().unwrap()).unwrap();
    let other = outside.path().join("unrelated");
    let detect = || {
        cli_command()
            .current_dir(&repo)
            .args(["--detect-secrets", "--dry-run"])
            .output()
            .unwrap()
    };
    symlink(&other, &path).unwrap();
    assert!(!detect().status.success());
    assert!(
        !other.exists(),
        "dangling link must not create another file"
    );
    std::fs::write(&other, b"private\n").unwrap();
    assert!(!detect().status.success());
    assert_eq!(std::fs::read(&other).unwrap(), b"private\n");
    std::fs::remove_file(&path).unwrap();
    std::fs::hard_link(&other, &path).unwrap();
    assert!(!detect().status.success());
    assert_eq!(std::fs::read(&other).unwrap(), b"private\n");
    std::fs::remove_file(&path).unwrap();

    assert!(detect().status.success());
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
        0
    );
    let original = std::fs::read(&path).unwrap();
    let second = detect();
    assert!(!second.status.success());
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[test]
fn detect_scans_large_unicode_and_binary_blobs_without_truncating_matches() {
    let repo = init_repo();
    let mut large = vec![b'x'; 3 * 1024 * 1024];
    large.extend_from_slice(b"\nreview-bloblarge\n");
    std::fs::write(repo.join("large.txt"), large).unwrap();
    write_file(
        &repo,
        "zh.txt",
        &format!("{}\nreview-unicode\n", "历史内容测试".repeat(1000)),
    );
    std::fs::write(repo.join("binary.bin"), b"\xff\0review-inbinary\0\xaa").unwrap();
    let lines = (0..540)
        .map(|i| format!("review-value{i:04}\n"))
        .collect::<String>();
    write_file(&repo, "many.txt", &lines);
    assert_eq!(run_git(&repo, &["add", "."]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "fixture"]).0, 0);

    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--detect-pattern",
            "(review-[a-z0-9]+)",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let contents = std::fs::read_to_string(repo.join("detected-secrets.txt")).unwrap();
    for value in [
        "review-bloblarge",
        "review-inbinary",
        "review-unicode",
        "review-value0539",
    ] {
        assert!(
            contents.contains(&fake_secrets::removed_rule(value)),
            "missed {value}"
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains(value));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(value));
    }
    assert_eq!(
        contents
            .lines()
            .filter(|s| s.ends_with("==>***REMOVED***"))
            .count(),
        543
    );
}

#[test]
fn detect_commit_and_tag_messages_can_be_redacted_with_the_reviewed_draft() {
    let repo = init_repo();
    write_file(&repo, "note", "review-blobvalue\n");
    assert_eq!(run_git(&repo, &["add", "."]).0, 0);
    assert_eq!(
        run_git(&repo, &["commit", "-qm", "contains review-commitvalue"]).0,
        0
    );
    assert_eq!(
        run_git(
            &repo,
            &["tag", "-a", "release", "-m", "contains review-tagvalue"]
        )
        .0,
        0
    );
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--detect-pattern",
            "(review-[a-z]+)",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let contents = std::fs::read_to_string(repo.join("detected-secrets.txt")).unwrap();
    for value in ["review-blobvalue", "review-commitvalue", "review-tagvalue"] {
        assert!(
            contents.contains(&fake_secrets::removed_rule(value)),
            "missed {value}"
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains(value));
        assert!(!String::from_utf8_lossy(&out.stderr).contains(value));
    }
    assert!(contents.contains("--replace-message"));
    assert!(contents.contains("commit message") && contents.contains("tag message"));
    let dir = tempfile::tempdir().unwrap();
    let rules = dir.path().join("reviewed.txt");
    std::fs::write(&rules, contents).unwrap();
    std::fs::remove_file(repo.join("detected-secrets.txt")).unwrap();
    let out = cli_command()
        .current_dir(&repo)
        .args(["--force", "--replace-text"])
        .arg(&rules)
        .arg("--replace-message")
        .arg(&rules)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    for cmd in [
        &["show", "HEAD:note"][..],
        &["log", "-1", "--format=%B"],
        &["cat-file", "-p", "refs/tags/release"],
    ] {
        let (code, text, err) = run_git(&repo, cmd);
        assert_eq!(code, 0, "{err}");
        assert!(
            text.contains("***REMOVED***") && !text.contains("review-"),
            "{text}"
        );
    }
}

#[test]
fn missing_blob_metadata_cannot_be_reported_as_a_complete_scan() {
    let repo = init_repo();
    let (code, lines, err) = run_git(&repo, &["rev-list", "--objects", "--all"]);
    assert_eq!(code, 0, "{err}");
    let missing: String = lines
        .lines()
        .map(|l| format!("{} missing\n", l.split_whitespace().next().unwrap()))
        .collect();
    let (out, _) = run_cli_with_git_fault(
        &repo,
        &["--detect-secrets", "--dry-run"],
        "cat-file --batch-check",
        0,
        &missing,
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("missing"),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[test]
fn reordered_metadata_cannot_change_an_existing_detection_draft() {
    let repo = init_repo();
    let (code, lines, err) = run_git(&repo, &["rev-list", "--objects", "--all"]);
    assert_eq!(code, 0, "{err}");
    let mut replies = Vec::new();
    for record in lines.lines() {
        let id = record.split_whitespace().next().unwrap();
        let (code, kind, err) = run_git(&repo, &["cat-file", "-t", id]);
        assert_eq!(code, 0, "{err}");
        let (code, size, err) = run_git(&repo, &["cat-file", "-s", id]);
        assert_eq!(code, 0, "{err}");
        replies.push(format!("{id} {} {}\n", kind.trim(), size.trim()));
    }
    replies.swap(0, 1);
    let draft = repo.join("detected-secrets.txt");
    std::fs::write(&draft, "previous draft").unwrap();
    let (out, _) = run_cli_with_git_fault(
        &repo,
        &["--detect-secrets", "--dry-run"],
        "cat-file --batch-check",
        0,
        &replies.concat(),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("unexpected object ID"),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(draft).unwrap(), "previous draft");
}

#[test]
fn detection_uses_a_single_git_batch_per_stage_for_a_long_history() {
    let repo = init_repo();
    import_many_plain_text_blobs(&repo, 6000);
    let (out, log) = run_cli_with_git_spy(&repo, &["--detect-secrets", "--dry-run"]);
    assert!(out.status.success(), "{out:?}");
    let commands = git_commands_for_repo(&repo, &log);
    let n = |op: &str| {
        commands
            .iter()
            .filter(|cmd| cmd.iter().any(|arg| arg.starts_with(op)))
            .count()
    };
    assert_eq!(n("--batch-check="), 1);
    assert_eq!(n("--batch"), 2);
    assert_eq!(n("rev-list"), 1);
    let summary = String::from_utf8_lossy(&out.stdout);
    assert!(
        summary.contains("6001 blobs") && summary.contains("2 commit messages"),
        "{summary}"
    );
}

#[test]
fn over_limit_or_malformed_underlying_objects_stop_before_publication() {
    let repo = init_repo();
    let (code, lines, err) = run_git(&repo, &["rev-list", "--objects", "--all"]);
    assert_eq!(code, 0, "{err}");
    let mut lines = lines.lines().map(|l| l.split_whitespace().next().unwrap());
    let oversized = format!(
        "{} commit 9\n{} tree 16\n{} blob 134217729\n",
        lines.next().unwrap(),
        lines.next().unwrap(),
        lines.next().unwrap()
    );
    let (out, _) = run_cli_with_git_fault(
        &repo,
        &["--detect-secrets", "--dry-run"],
        "cat-file --batch-check",
        0,
        &oversized,
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("128 MiB"),
        "{out:?}"
    );
    assert!(out.stdout.is_empty());
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[test]
fn shallow_history_is_not_reported_as_a_complete_scan() {
    let src = init_repo();
    write_file(&src, "next", "next\n");
    assert_eq!(run_git(&src, &["add", "."]).0, 0);
    assert_eq!(run_git(&src, &["commit", "-qm", "another"]).0, 0);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (code, _, err) = run_git(
        &src,
        &[
            "clone",
            "--quiet",
            "--no-local",
            "--depth=1",
            ".",
            dir.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{err}");
    let out = cli_command()
        .current_dir(dir)
        .args(["--detect-secrets", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("shallow"));
    assert!(!dir.join("detected-secrets.txt").exists());
}

#[test]
fn detection_draft_cannot_turn_a_match_into_an_executable_rule() {
    let repo = init_repo();
    let mark = "regex:reviewdanger";
    write_file(&repo, "file", &format!("line {mark}\n"));
    assert_eq!(run_git(&repo, &["add", "."]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "fixture"]).0, 0);
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--dry-run",
            "--detect-pattern",
            "(regex:review[a-z]+)",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("rule"), "{err}");
    assert!(!err.contains(mark));
    assert!(out.stdout.is_empty());
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[cfg(unix)]
#[test]
fn detection_cannot_certify_a_missing_payload() {
    use std::os::unix::fs::PermissionsExt;
    let repo = init_repo();
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join("git");
    std::fs::write(
        &git,
        r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--batch" ]; then
    while read -r oid; do printf '%s missing\n' "$oid"; done
    exit 0
  fi
done
exec "$FRRS_REAL_GIT" "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = cli_command();
    cmd.current_dir(&repo)
        .args(["--detect-secrets", "--dry-run"])
        .env("FRRS_REAL_GIT", find_git_on_path());
    prepend_path(&mut cmd, dir.path());
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("missing") && err.contains("scan blob candidates"),
        "{err}"
    );
    assert!(out.stdout.is_empty());
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[test]
fn unrepresentable_binary_capture_cannot_appear_as_a_clean_scan() {
    let repo = init_repo();
    std::fs::write(repo.join("bytes"), b"review-raw-\xff\x00").unwrap();
    assert_eq!(run_git(&repo, &["add", "."]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "binary"]).0, 0);
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--dry-run",
            "--detect-pattern",
            r"(?-u:(review-raw-\xFF))",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("UTF-8") && !err.contains("review-raw"),
        "{err}"
    );
    assert!(out.stdout.is_empty());
    assert!(!repo.join("detected-secrets.txt").exists());
}

#[test]
fn replacement_refs_cannot_hide_an_original_payload_from_detection() {
    let repo = init_repo();
    write_file(&repo, "file", "review-obscured\n");
    assert_eq!(run_git(&repo, &["add", "."]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "add file"]).0, 0);
    let oid = run_git(&repo, &["rev-parse", "HEAD:file"]).1;
    let replacement = run_git(&repo, &["rev-parse", "HEAD:README.md"]).1;
    assert_eq!(
        run_git(&repo, &["replace", oid.trim(), replacement.trim()]).0,
        0
    );
    assert_eq!(run_git(&repo, &["show", "HEAD:file"]).1, "hello");
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--dry-run",
            "--detect-pattern",
            "(review-obscured)",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let draft = std::fs::read_to_string(repo.join("detected-secrets.txt")).unwrap();
    assert!(draft.contains("review-obscured"));
}

#[test]
fn detection_cannot_certify_an_empty_inventory_when_a_branch_exists() {
    let repo = init_repo();
    let (out, _) = run_cli_with_git_fault(
        &repo,
        &["--detect-secrets", "--dry-run"],
        "rev-list --objects --all",
        0,
        "",
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(!repo.join("detected-secrets.txt").exists());
    assert!(out.stdout.is_empty());
}

#[test]
fn detection_cannot_follow_git_environment_to_another_repository() {
    let first = init_repo();
    let second = init_repo();
    let out = cli_command()
        .current_dir(&first)
        .args(["--detect-secrets", "--dry-run"])
        .env("GIT_DIR", second.join(".git"))
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert!(!first.join("detected-secrets.txt").exists());
    assert!(!second.join("detected-secrets.txt").exists());
}

#[test]
fn detection_rejects_selectors_and_rewrites_before_writing_any_draft() {
    let repo = init_repo();
    for extra in [
        &["--ref", "HEAD"][..],
        &["--refs", "--all"],
        &["--partial"],
        &["--path", "file"],
        &["--path-glob", "*.env"],
        &["--path-regex", "^file$"],
        &["--invert-paths"],
        &["--path-rename", "old:new"],
        &["--subdirectory-filter", "docs"],
        &["--to-subdirectory-filter", "docs"],
        &["--no-data"],
        &["--max-blob-size", "3M"],
        &["--strip-blobs-with-ids", "ids"],
        &["--replace-text", "rules"],
        &["--replace-message", "rules"],
        &["--analyze"],
        &["--sensitive"],
        &["--backup"],
        &["--backup-path", "copy.bundle"],
        &["--target", "separate"],
    ] {
        let out = cli_command()
            .current_dir(&repo)
            .args(extra)
            .args(["--detect-secrets", "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{extra:?} {out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("--detect-secrets"));
        assert!(out.stdout.is_empty());
        assert!(!repo.join("detected-secrets.txt").exists());
    }
    for (refs, partial) in [(vec!["HEAD".into()], false), (vec!["--all".into()], true)] {
        let result = filter_repo_rs::run(&filter_repo_rs::Options {
            source: repo.clone(),
            refs,
            partial,
            detect_secrets: true,
            ..Default::default()
        });
        assert!(matches!(
            result,
            Err(filter_repo_rs::FilterRepoError::InvalidOptions(_))
        ));
        assert!(!repo.join("detected-secrets.txt").exists());
    }
}

#[test]
fn detection_uses_source_without_redirecting_the_draft_to_another_directory() {
    let source = init_repo();
    let other = init_repo();
    let detect = || {
        let mut command = cli_command();
        command
            .current_dir(&other)
            .args(["--detect-secrets", "--no-fetch", "--source"])
            .arg(&source);
        command
    };
    let out = detect().args(["--target", "."]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!source.join("detected-secrets.txt").exists());
    let out = detect().output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(source.join("detected-secrets.txt").exists());
    assert!(!other.join("detected-secrets.txt").exists());
}

#[test]
fn detection_budget_rejects_invalid_values_and_never_skips_an_oversized_blob() {
    const BUDGET: &str = "FRRS_DETECT_MAX_OBJECT_SIZE";
    let repo = init_repo();
    let mut data = vec![b'.'; 1024];
    let needle = b"\ntoken=review-demo-only";
    data[1024 - needle.len()..].copy_from_slice(needle);
    std::fs::write(repo.join("payload"), data).unwrap();
    assert_eq!(run_git(&repo, &["add", "payload"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "add"]).0, 0);
    assert_eq!(run_git(&repo, &["rm", "-q", "payload"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "delete"]).0, 0);
    let detect = |budget: &str| {
        cli_command()
            .current_dir(&repo)
            .args(["--detect-secrets", "--dry-run"])
            .env(BUDGET, budget)
            .output()
            .unwrap()
    };
    for invalid in [
        "",
        "0",
        "-1",
        "1MB",
        "unlimited",
        "18446744073709551615G",
        "1023",
    ] {
        let out = detect(invalid);
        assert!(!out.status.success(), "{invalid}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(BUDGET), "{err}");
        assert!(!err.contains("review-demo-only"));
        assert!(out.stdout.is_empty());
        assert!(!repo.join("detected-secrets.txt").exists());
    }
    let out = detect("1K");
    assert!(out.status.success(), "{out:?}");
    let draft = std::fs::read_to_string(repo.join("detected-secrets.txt")).unwrap();
    assert!(draft.contains("review-demo-only==>***REMOVED***"));
    let out = cli_command()
        .current_dir(&repo)
        .args(["--dry-run", "--path", "payload"])
        .env(BUDGET, "unlimited")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn absent_or_empty_custom_matches_fail_without_a_partial_draft() {
    let repo = init_repo();
    write_file(&repo, "fixture", "token=OTHER_FAKE_VALUE\nEXAMPLE_BETA\n");
    assert_eq!(run_git(&repo, &["add", "fixture"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "fixture"]).0, 0);
    for pattern in ["(EXAMPLE_ALPHA)|EXAMPLE_BETA", "EXAMPLE_()BETA", "^"] {
        let out = cli_command()
            .current_dir(&repo)
            .args([
                "--detect-secrets",
                "--dry-run",
                "--detect-pattern",
                "first-pattern",
                "--detect-pattern",
                pattern,
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("--detect-pattern #2"), "{error}");
        assert!(!error.contains("EXAMPLE") && !error.contains("OTHER_FAKE"));
        assert!(out.stdout.is_empty());
        assert!(!repo.join("detected-secrets.txt").exists());
    }
}

#[test]
fn assignments_are_redacted_through_the_end_or_fail_at_the_value_limit() {
    let repo = init_repo();
    let long = format!("{}FAKE_END_123", "A".repeat(256));
    let max = "B".repeat(4096);
    write_file(
        &repo,
        "file",
        &format!("token={long}\ngemini_key='{max}'\n"),
    );
    assert_eq!(run_git(&repo, &["add", "file"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", "fixture"]).0, 0);
    let scan = || {
        cli_command()
            .current_dir(&repo)
            .args(["--detect-secrets", "--dry-run"])
            .output()
            .unwrap()
    };
    let out = scan();
    assert!(out.status.success(), "{out:?}");
    let path = repo.join("detected-secrets.txt");
    let draft = std::fs::read_to_string(&path).unwrap();
    for value in [&long, &max] {
        assert!(draft
            .lines()
            .any(|line| line == fake_secrets::removed_rule(value)));
    }
    let dir = tempfile::tempdir().unwrap();
    let rules = dir.path().join("rules");
    std::fs::write(&rules, draft).unwrap();
    std::fs::remove_file(&path).unwrap();
    let out = cli_command()
        .current_dir(&repo)
        .args(["--force", "--sensitive", "--no-fetch", "--replace-text"])
        .arg(rules)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        run_git(&repo, &["show", "HEAD:file"]).1.trim_end(),
        "token=***REMOVED***\ngemini_key='***REMOVED***'"
    );
    write_file(&repo, "file", &format!("token={max}C\n"));
    assert_eq!(run_git(&repo, &["commit", "-qam", "over limit"]).0, 0);
    let out = scan();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(error.contains("4096") && !error.contains("BBBB"), "{error}");
    assert!(!path.exists());
}

#[test]
fn reviewed_draft_redacts_every_byte_of_prefix_and_crossing_matches() {
    let repo = init_repo();
    let example = "token=EXAMPLEONLY token=EXAMPLEONLYREMAINDER ABCDEFG";
    write_file(&repo, "example.txt", example);
    assert_eq!(run_git(&repo, &["add", "example.txt"]).0, 0);
    assert_eq!(run_git(&repo, &["commit", "-qm", example]).0, 0);
    assert_eq!(run_git(&repo, &["tag", "-a", "test", "-m", example]).0, 0);
    let out = cli_command()
        .current_dir(&repo)
        .args([
            "--detect-secrets",
            "--detect-pattern",
            "ABCDE",
            "--detect-pattern",
            "CDEFG",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let path = repo.join("detected-secrets.txt");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents
        .lines()
        .any(|s| s == "# filter-repo-rs: redact-overlaps-v1"));
    for expected in ["EXAMPLEONLY", "EXAMPLEONLYREMAINDER", "ABCDE", "CDEFG"] {
        let rule = fake_secrets::removed_rule(expected);
        assert!(contents.lines().any(|line| line == rule));
    }
    let temp = tempfile::tempdir().unwrap();
    let rules = temp.path().join("rules.txt");
    std::fs::write(&rules, contents).unwrap();
    std::fs::remove_file(path).unwrap();
    let out = cli_command()
        .current_dir(&repo)
        .args(["--force", "--sensitive", "--no-fetch", "--replace-text"])
        .arg(&rules)
        .arg("--replace-message")
        .arg(&rules)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let redacted = "token=***REMOVED*** token=***REMOVED*** ***REMOVED***";
    for command in [
        &["show", "HEAD:example.txt"][..],
        &["log", "-1", "--format=%B"],
        &["for-each-ref", "--format=%(contents)", "refs/tags/test"],
    ] {
        let (code, text, err) = run_git(&repo, command);
        assert_eq!(code, 0, "{err}");
        assert_eq!(text.trim_end(), redacted, "{command:?}");
    }
}

#[test]
fn generated_rules_cover_overlaps_across_scan_and_rewrite_buffers() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("source");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let (code, stdout, stderr) = run_git(&repo, args);
        assert_eq!(code, 0, "{args:?}: {stderr}");
        stdout
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Detection Test"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "core.autocrlf", "false"]);
    let mut input = Vec::new();
    let mut expected = Vec::new();
    // Supply the three distinct values only via the built-in assignment
    // detector. The final three occurrences join overlapping values in
    // unlabelled binary data. Two also cross the scanner's 1 MiB boundary.
    let mib = 1024 * 1024;
    for (boundary, token) in [
        (mib, "VALUE_PREFIX"),
        (2 * mib, "VALUE_PREFIX_ABCDEF"),
        (3 * mib, "ABCDEF_TAIL"),
        (4 * mib, "VALUE_PREFIX_ABCDEF_TAIL"),
        (4 * mib + 64 * 1024, "VALUE_PREFIX_ABCDEF_TAIL"),
        (8 * mib, "VALUE_PREFIX_ABCDEF_TAIL"),
    ] {
        let assignment = boundary <= 3 * mib;
        let prefix = if assignment { "\ntoken=" } else { "\n" };
        let offset = boundary - prefix.len() - if assignment { 4 } else { 16 };
        let padding = offset - input.len();
        input.resize(offset, 0);
        expected.resize(expected.len() + padding, 0);
        input.extend_from_slice(prefix.as_bytes());
        input.extend_from_slice(token.as_bytes());
        expected.extend_from_slice(prefix.as_bytes());
        expected.extend_from_slice(b"***REMOVED***");
    }
    std::fs::write(repo.join("sample.bin"), input).unwrap();
    git(&["add", "sample.bin"]);
    git(&["commit", "--no-gpg-sign", "-qm", "large sample"]);
    let out = cli_command()
        .current_dir(&repo)
        .args(["--detect-secrets", "--dry-run"])
        .env("FRRS_DETECT_MAX_OBJECT_SIZE", "9M")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let draft = root.path().join("rules.txt");
    std::fs::rename(repo.join("detected-secrets.txt"), &draft).unwrap();
    let contents = std::fs::read_to_string(&draft).unwrap();
    assert_eq!(
        contents
            .lines()
            .filter(|s| s.ends_with("==>***REMOVED***"))
            .count(),
        3
    );
    let out = cli_command()
        .current_dir(&repo)
        .args(["--force", "--replace-text"])
        .arg(&draft)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let body = git(&["show", "HEAD:sample.bin"]);
    assert_eq!(body.len(), expected.len());
    assert!(body.as_bytes() == expected.as_slice());
}
