# filter-repo-rs

Rewrite Git history to remove files, replace sensitive text, or move a directory to the repository root. Preview the scope before running a rewrite.

## Install

Use stable Rust and have Git on PATH. For a local checkout, run `cargo install --path filter-repo-rs --locked` from the workspace root. To install from [crates.io](https://crates.io/crates/filter-repo-rs/1.3.1), run the following commands.

```sh
cargo install filter-repo-rs --version '=1.3.1' --locked
git --version
filter-repo-rs --version
```

## Preview the history of one branch

Run in an independent full clone. This example counts changes under `data/` in local `main` and shows how many changes would remain selected after inversion.

```sh
filter-repo-rs --preview-json --refs refs/heads/main --path data/ --invert-paths
```

Read the exit status first. On success, stdout contains one JSON object with `status` set to `matched` or `no_match`. On failure, check `stage` and stderr. `counts.matched` counts original file changes before inversion. `counts.selected` counts changes after inversion. Neither predicts how many commit IDs will change. In range previews the optional top-level `inherited_path_changes` counts unchanged inherited entries moved or removed. Even `no_match` can change the selected tree. Preview skips import and final verification.

Repeat `--refs` for each revision. Omitting the flag selects all refs. Path matching uses byte prefixes. For an exact file use `--path-regex '^docs/secret\.md$'`.

In `--path-glob`, `*` and `?` stay within one directory component and `?` matches one byte. `**` can cross directories. The slash in `**/` is optional, so `**/main.rs` also matches `src/not-main.rs`. To select only files named `main.rs`, use `--path-regex '(^|/)main\.rs$'`.

## Rust library in 1.3.1

Version 1.3.1 uses `filter-repo-core` 0.2.1. The `run_plan` API was introduced in 1.3.0. The library returns selector counts in memory. The example prints the counts and warnings.

```rust
use filter_repo_rs::{run_plan, FilterRepoResult, Options};

fn main() -> FilterRepoResult<()> {
    let options = Options {
        paths: vec![b"src/".to_vec()],
        dry_run: true,
        preview_json: true,
        ..Options::default()
    };
    let plan = options.validated_rewrite_plan()?;
    let result = run_plan(plan)?;
    if let Some(counts) = result.preview {
        println!("matched={}, selected={}", counts.matched, counts.selected);
    }
    for warning in result.warnings {
        eprintln!("{}", warning.code());
    }
    Ok(())
}
```

The plan binds repository locations, replacement and identity rules, mailmaps and blob ID lists. Inspect the locations with `source()` and `target()` and the normalized policies with `as_plan()`. Extracting the policies with `into_inner()` consumes the executable plan.

The public `Options` fields are unchanged from 1.2.0. To parse the new `--keep-last-small-blob` flag, use `opts::parse_args_with_policy()`. The original `opts::parse_args()` rejects this opt-in.

Each plan runs once. The repository, previous commit map and any debug stream contents are read at execution. The result includes maps, statistics, a summary, warnings and the actual backup path when present. A pruned commit maps to `None`. Preview maps are empty.

Path samples in the summary use the original path bytes before renaming. A blob excluded by both size and object ID counts in both categories.

`run(&Options)` prepares a fresh plan for each rewrite. Both library entry points run silently and refuse operations that require confirmation. Requested reports and drafts are still written. Library cleanup defaults to off. Use `analysis::generate_report` and `detect::generate_report` to inspect a repository without publishing reports or drafts. Both readers use private temporary files for batch requests. These files use full binary object IDs. Only the active Git query needs a text ID list.

## Rewrite safely

Version 1.2.0 introduced a configurable detection limit and a recovery record. Check `filter-repo-rs --version` before running an existing script in a disposable clone.

- Start each job in a new clone. A normal full in-place rewrite removes `origin` and performs cleanup. Partial rewrites stay local and may leave other refs pointing to old history.
- Size and ID filters also remove selected tags that point at a discarded blob. Review the tag count and signature warnings before publishing. Verify an independent backup before using `--force`.
- `--max-blob-size` deletes the path on an oversized update by default. Add `--keep-last-small-blob` or use `opts.validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob)` with `run_plan` to leave the rewritten first parent's version in place. A new or previously deleted path stays absent. Explicit ID exclusions still delete paths. This option requires a size limit and is forbidden with `--sensitive`, even in previews.
- Secret detection scans all reachable local history. It rejects ref and path filters. Even with `--dry-run`, it creates a private `detected-secrets.txt` and refuses to overwrite an existing draft. Keep the generated header when reviewing the draft outside the clone so overlapping matches are removed together.
- Custom patterns use capture group 1 when defined, otherwise the full match. Absent or empty captures, empty matches and values over 4,096 bytes stop the scan without a new draft. Assignment rules check the full value. Rule priority stays consistent across chunks.
- The scan limit is 128 MiB per object. Exceeding it stops the scan without writing a new draft. If memory permits, retry with a larger limit such as `FRRS_DETECT_MAX_OBJECT_SIZE=256M`. Regex and glob replacements have a separate 500 MiB limit.
- Filter previews leave rewrite maps and markers untouched. Optional reports use `.git/filter-repo/preview/`. Check the exit status before reading a preview or analysis report. A failed write can leave an older report in place.
- Leave out `--no-data` when using `--replace-text`. Store one full blob ID per line for `--strip-blobs-with-ids`, matching the repository format. Use the same object format for both repositories.
- Rust callers selecting specific `Options.refs` get a partial rewrite. The default `["--all"]` means a full rewrite unless `partial` is set.
- Path pruning can collapse an empty merge when each filtered side becomes redundant with the first parent's history. Use `--prune-degenerate never` to retain degenerate merges.
- Only `--dump-streams` writes raw debug exports. They can contain removed data. Inspect reports, old exports, backups and detection drafts before sharing.
- On a git/git rename preview with 86,801 commits, peak extra disk use was about 10.9 GiB with `--dump-streams` and 160 MiB with `--dump-streams --no-data`. Both can expose paths and messages.
- Literal `--replace-text` matches binary bytes, including files containing NUL. Check for damage. Blobs shared with retained paths survive directory removal. Review backups, other clones and remotes separately.
- One nonempty equal-byte-length literal streams blobs over 8 MiB without a full temporary copy. Budget for Git packing, optional dumps and other replacement modes.
- ID-only export/import and GC use a temporary `core.deltaBaseCacheLimit=32m` when that setting, `core.packedGitLimit` and `core.packedGitWindowSize` are all unset. Total memory use can be higher.
- In a range, `--replace-text` checks unchanged inherited files that move. With `--sensitive` it checks all retained inherited files. Include the parent history if a rule matches. A selected tag that still exposes removed content stops a sensitive rewrite.
- On a disk-full error, check the repository, temporary and backup volumes. Verify refs, HEAD and any recovery record before retrying. New refs can already be visible when GC fails.
- Repeat rewrites make a private temporary copy of a previous `commit-map` of 1 MiB or more. Reserve disk space for it. The index is built only for potential message references.
- Real rewrites update commit and tag messages from the first run. Use full IDs for previously exported commits. Ambiguous abbreviations stay unchanged. A preserved `change-id` must appear once after the committer and contain 1–245 printable ASCII bytes without spaces.
- Selected Notes, unsupported metadata and unsafe submodule moves stop publication. Excluding Notes retains their original associations.
- Refs and HEAD are rechecked after checkout, before cleanup and before success. An aborted ref transaction restores the previous `already_ran` marker only after verifying the original state.
- Stop on any failure. After a failed checkout, the tool attempts recovery only if refs and HEAD still match the proposed rewrite. Later steps can leave partial state. Inspect `filter-repo/recovery.json` in the Git directory and retry in a fresh clone. A completed rewrite archives obsolete optional reports and ref maps under `previous-*/`. The CLI never pushes automatically.

## 中文使用说明

`--path-glob` 中，`*` 和 `?` 不跨目录，`?` 匹配一个字节，`**` 可以跨目录。`**/` 中的斜杠可省略，因此 `**/main.rs` 也会匹配 `src/not-main.rs`。要精确选择各目录下名为 `main.rs` 的文件，请用 `--path-regex '(^|/)main\.rs$'`。

上面的 Rust 示例使用 1.3.0 新增的 `run_plan`。1.3.1 依赖 `filter-repo-core` 0.2.1。`Options::validated_rewrite_plan()` 固定仓库路径，读取替换、身份、mailmap 和文件对象 ID 规则。可通过 `source()` 和 `target()` 查看路径，通过 `as_plan()` 查看归一化后的策略。使用 `into_inner()` 取出策略会消耗可执行计划。

每份计划只能执行一次。仓库现状、已有的提交映射和可选调试流的内容在执行时读取。返回结果包括映射、统计、摘要、警告和实际备份路径。被裁剪的提交对应 `None`，预演时映射为空。

`Options` 保留 1.2.0 的全部字段。解析新增的 `--keep-last-small-blob` 参数时请使用 `opts::parse_args_with_policy()`。旧接口 `opts::parse_args()` 会拒绝该参数。

`run(&Options)` 每次改写都会重新建计划。两个库入口都保持静默，遇到需要确认的操作会停止，显式请求的报告和草稿仍会写入文件。库默认关闭清理。只读查询可使用 `analysis::generate_report` 和 `detect::generate_report`，两者都使用私有临时文件保存批量查询请求，不会在仓库中生成报告或草稿。临时文件保留完整的二进制对象 ID，只为当前 Git 查询生成文本 ID 列表。

从 1.2.0 起，工具支持配置检测上限并记录恢复信息。请先运行 `filter-repo-rs --version` 核对版本，再在独立完整克隆中运行已有脚本。

- `--max-blob-size` 默认删除超限更新的路径。加上 `--keep-last-small-blob` 或用 `run_plan` 执行 `opts.validated_rewrite_plan_with_oversize_policy(OversizePolicy::KeepLastSmallBlob)` 返回的计划，可以沿用改写后首父提交中的版本。此前已删除的文件不会恢复。按 ID 排除仍会删除路径，敏感清理和相应预演禁止回退。
- 路径剪枝后，若所有侧分支都已包含在首父历史中，空合并可以折叠到首父提交。用 `--prune-degenerate never` 保留退化合并。
- `--detect-secrets` 扫描本地所有可达历史，拒绝按引用或路径筛选。即使带上 `--dry-run`，也会创建私有草稿 `detected-secrets.txt`，不会覆盖已有草稿。请移到克隆外私下审核，并保留头部注释，以完整清除重叠匹配的内容。
- 自定义正则优先取第一捕获组，未定义捕获组时取整个匹配。捕获组未参与匹配、捕获值或整个匹配为空、匹配值超过 4,096 字节时，扫描停止且不生成新草稿。赋值规则检查完整值，分块读取不改变规则优先级。
- 检测默认上限为每个对象 128 MiB。超限时停止扫描，不生成新草稿。内存充足时，可设置 `FRRS_DETECT_MAX_OBJECT_SIZE=256M` 后重试。正则和 glob 替换另有 500 MiB 上限。
- 按范围预演时，可选顶层字段 `inherited_path_changes` 统计被移动或删除的未改动继承条目。即使状态为 `no_match`，实际文件树也可能改变。预演跳过导入和最终校验。
- 预演和分析报告写入失败时，旧报告可能仍然存在。读取报告前请先核对本次命令的退出码。
- 摘要样本使用重命名前的原始路径字节。文件对象既超限又命中排除 ID 时，两类都计数。
- 普通预演不转储流。git/git 的 86,801 次提交目录改名预演中，`--dump-streams` 的额外磁盘占用峰值约为 10.9 GiB，加 `--no-data` 后约为 160 MiB。两者都可能暴露路径和提交消息。替换文件内容时不能加 `--no-data`。
- `--replace-text` 字面量规则会匹配含 NUL 的二进制文件，请检查是否损坏文件。删除目录后，与保留路径共享的对象依然可达。请另行检查备份、其他克隆和远端副本。
- 单条非空、替换前后字节数相同的字面量规则可直接流式处理超过 8 MiB 的文件对象。仍需为 Git 打包、显式转储和其他类型的替换预留资源。
- 当 `core.deltaBaseCacheLimit`、`core.packedGitLimit` 和 `core.packedGitWindowSize` 都未配置时，仅传递对象 ID 的导出、导入以及 GC 临时使用 `core.deltaBaseCacheLimit=32m`。进程总内存仍可能更高。
- 范围改写使用 `--replace-text` 时会检查被移动的未改动继承文件，启用 `--sensitive` 后会检查所有保留的继承文件。命中规则时请将父提交历史纳入范围。若选中的标签仍指向被移除的内容，敏感模式会停止。
- 磁盘空间不足时，检查仓库、临时文件和备份所在的卷。重试前核对引用、HEAD 和恢复记录。GC 失败时，新引用可能已生效。
- 若旧 `commit-map` 达到 1 MiB，请预留临时磁盘空间存放私有副本。只有消息中存在可能的提交引用时，工具才建立索引。
- 从首次正式改写起，工具会更新提交消息和附注标签正文中的提交引用。建议使用已导出提交的完整 ID，歧义短 ID 会原样保留。可保留的 `change-id` 须在 committer 后出现一次，值为 1 至 245 个不含空格的可打印 ASCII 字节。
- 改写前请验证独立备份。选中 Git Notes、元数据无法保留或子模块路径会失效时，工具会在更新引用前停止。部分改写可能保留旧历史，工具不会自动推送。
- 检出后、清理前和报告成功前都会复核引用与 HEAD。引用事务中止后，只有确认原状态已恢复，才会还原旧的 `already_ran` 标记。
- 失败后请停止后续任务。检出失败时，仅当引用和 HEAD 仍与预期结果相符，工具才尝试恢复。后续步骤仍可能留下部分结果。请检查 Git 目录下的 `filter-repo/recovery.json`，在独立克隆中重试。旧的可选报告和引用映射会在不再生成时归档到 `previous-*/`。

The [1.3.1 POSIX snapshot example](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/filter-repo-rs/examples/keep-latest-data.sh) uses an empty configuration for both preview and rewrite. It preserves tracked configuration files and supports histories containing only `data/`.

1.3.1 的 POSIX 快照示例在预演和正式改写时使用同一份空配置，保留受跟踪的配置文件，也支持历史中只有 `data/` 的仓库。

[Source guide](https://github.com/Cactusinhand/filter-repo-rs/blob/main/README.md) · [源码版中文指南](https://github.com/Cactusinhand/filter-repo-rs/blob/main/README.zh-CN.md)

## Version 1.3.1

[Full guide](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/README.md) · [中文文档](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/README.zh-CN.md) · [Keep the latest data snapshot](https://github.com/Cactusinhand/filter-repo-rs/blob/v1.3.1/filter-repo-rs/examples/keep-latest-data.sh) · [Release notes](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.3.1)

## License

MIT. Inspired by [git-filter-repo](https://github.com/newren/git-filter-repo).
