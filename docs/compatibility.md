# Compatibility with Python git-filter-repo

[中文](#zh-cn)

The comparison uses this checkout and Python git-filter-repo
2.47.0 (`a40bce548d2c`) with Git 2.55.0 on macOS ARM64. The 19 cases cover the
examples below. A passing comparison includes the documented differences.

**Review literal file selectors before a destructive rewrite.** In the test
history, `docs/name.bak` was added and then deleted. Both tools leave the
same final tree after `--path docs/name --invert-paths`. Rust also removes
both changes to the sibling. For this one file, use
`--path-regex '^docs/name$' --invert-paths`. Escape regex metacharacters
in other names. Use a trailing slash for directories.

| Group | Cases | Observed behavior |
| --- | ---: | --- |
| C1 · Paths | 5 | Rust uses byte prefixes for literal selection and renaming. Python leaves the same-prefix sibling alone. The anchored regex, glob inversion and directory rename examples agree. |
| C2 · Pruning | 2 | Both preserve ordered independent parents. A side pruned back to an ancestor of the first parent also loses its empty merge. Rust preserves independent roots and originally empty single-parent commits. |
| C3 · Refs | 2 | Both preserve the checked-out branch, migrate a topic branch, and rename lightweight and annotated tags in the fixtures. The branch rename compares Rust's `--branch-rename` with a fixed Python refname callback. |
| C4 · Content and identities | 3 | Both allow a blob exactly at the limit. Rust normally deletes a path that grows too large. Add `--keep-last-small-blob` to skip that update as Python does. Sensitive mode rejects this fallback. Rust retains the original annotated tagger under `--mailmap`. Python remaps it, changing the tag ID. Audit taggers separately when removing personal data. |
| C5 · Maps | 1 | Both encode a pruned commit with a zero ID. Rust writes a headerless `commit-map` and only emits `ref-map` for name changes, as old/new names. Python includes headers and reports old/new IDs per original ref. |
| C6 · Scope and reruns | 3 | Sensitive mode with `--no-fetch` keeps origin. A scoped rewrite leaves other history reachable. After two renames Rust maps the most recent input to the output. Python maps the original input to the output. Rust rejects Python's marker even in preview. Use separate fresh clones. |
| C7 · Blob IDs | 2 | The SHA-1 results agree. Rust also removes the requested SHA-256 blob. In this SHA-256 fixture Python 2.47.0 fails while parsing a 64-digit ID, with HEAD unchanged but origin already removed. |
| C8 · Repository isolation | 1 | Rewriting from a non-bare source into an independent empty bare target produces equal refs and HEAD. The source snapshot is unchanged and maps are written to the target. |

## Reproduce

Use Python 3.10+, a Git build with SHA-256 support and a trusted upstream
executable. Run from the workspace root. No remote access is needed for the
comparisons. The runner creates synthetic histories and disposable clones,
checks the source, and runs `git fsck` on rewritten repositories.

```sh
cargo build --locked --release -p filter-repo-rs
python3 -B scripts/test_compatibility.py --rust target/release/filter-repo-rs
```

The runner prints all tool versions. Use `--reference PATH` to choose the Python
executable and `--group C1` through `--group C8` to isolate a group. A changed
upstream outcome, including new SHA-256 support, should trigger a review.
The comparison is optional and separate from the Rust test suites.

<a id="zh-cn"></a>

## 与 Python git-filter-repo 的兼容性

对照使用 macOS ARM64、Git 2.55.0、当前工作分支及 Python
git-filter-repo 2.47.0（`a40bce548d2c`）。19 个用例只覆盖表中场景，已知差异也有明确断言。

**清理单个文件前，先确认路径范围。** 测试里的 `docs/name.bak` 曾被添加，随后删除。
执行 `--path docs/name --invert-paths` 后，两个工具的最终文件树相同，但 Rust 还会移除
该备份文件的两条历史变更。只移除示例中的单个文件可用
`--path-regex '^docs/name$' --invert-paths`。其他文件名中的正则特殊字符需要转义，目录名请带结尾斜杠。

| 组别 | 用例 | 实测结果 |
| --- | ---: | --- |
| C1 · 路径 | 5 | Rust 按字节前缀选择和改名，Python 保留上述同前缀文件。锚定正则、glob 反选和目录改名的结果一致。 |
| C2 · 剪枝 | 2 | 两边都保留独立的父节点及其顺序。侧分支裁剪后只剩首父的祖先时，空合并也会被裁掉。Rust 会保留独立根和原本为空的单父提交。 |
| C3 · 引用 | 2 | 当前分支、主题分支、轻量标签和附注标签结果一致。分支改名使用 Rust 的 `--branch-rename` 与 Python 固定回调对照。 |
| C4 · 内容与身份 | 3 | 两边都保留恰好达到大小上限的对象。文件增大到超限时，Rust 默认删除路径，加 `--keep-last-small-blob` 后与 Python 一样跳过本次更新。敏感模式禁止该选项。使用 `--mailmap` 时 Rust 保留原 tagger，Python 会改写，标签 ID 因此不同。清理个人信息时需单独检查附注标签的签署人信息。 |
| C5 · 映射 | 1 | 两边都用全零 ID 表示被裁剪的提交。Rust 的 `commit-map` 没有表头，`ref-map` 仅在改名时写入旧名和新名。Python 有表头，按原引用记录新旧 ID。 |
| C6 · 范围和重复执行 | 3 | 敏感模式加 `--no-fetch` 保留 origin，局部改写会留下范围外的历史。连续改名两次后，Rust 记录本轮映射，Python 串联原始映射。Rust 预演也会拒绝 Python 的运行标记，请用不同的新克隆。 |
| C7 · 对象 ID | 2 | SHA-1 结果一致。Rust 成功移除指定的 SHA-256 对象。该用例下 Python 2.47.0 解析 64 位十六进制 ID 时失败，HEAD 没变，但 origin 已移除。 |
| C8 · 仓库隔离 | 1 | 非裸源仓库改写到独立空裸目标仓库，两边引用及 HEAD 一致，源仓库快照未变，映射写在目标仓库。 |

按[复现命令](#reproduce)在工作区根目录执行。需要 Python 3.10+、支持 SHA-256 的 Git 和可信的上游可执行文件。脚本仅在临时仓库运行，可用 `--reference PATH` 指定上游工具，用 `--group C1` 至 `--group C8` 单独复测。若参考版本改变行为，请先核查差异再更新断言。
