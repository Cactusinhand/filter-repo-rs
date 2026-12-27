# filter-repo-rs

[English](README.md) | [中文](README.zh-CN.md)

> 🦀 快速、安全的 Git 历史重写工具 — 清除密钥、瘦身仓库、重构路径。

## 解决什么问题？

| 😱 痛点                 | ✅ 一条命令                                             |
| ----------------------- | ------------------------------------------------------- |
| 密钥/Token 不小心提交了 | `filter-repo-rs --replace-text ../secrets.txt --sensitive` |
| 需要检测历史中的潜在敏感信息 | `filter-repo-rs --detect-secrets --dry-run`         |
| 仓库太大，clone 半天    | `filter-repo-rs --max-blob-size 10M`                    |
| 想把子目录拆成独立仓库  | `filter-repo-rs --subdirectory-filter frontend`         |
| 批量改 tag/branch 前缀  | `filter-repo-rs --tag-rename v1.:legacy/v1.`            |
| 删除历史中的指定文件    | `filter-repo-rs --path-regex '^docs/secret\.md$' --invert-paths` |
| 统一作者/提交者身份信息 | `filter-repo-rs --mailmap .mailmap`                     |
| 分析仓库健康度          | `filter-repo-rs --analyze`                              |

从 Python git-filter-repo 迁移时，请先查看[兼容性实测矩阵](docs/compatibility.md#zh-cn)，再复用路径规则、mailmap 或读取映射的脚本。

## 在脚本中预演

从 **1.1.0** 起，可以先检查哪些文件变更会命中，再决定是否改写。升级前请留意，1.0.5 的预演可能覆盖正式映射，报告旁也可能留有原始历史导出。请在一次性完整克隆中使用新版本。

```sh
# 把新构建放在 PATH 中，在独立克隆内执行
filter-repo-rs --preview-json --refs refs/heads/main --path data/ --invert-paths
```

`--preview-json` 自动启用 `--dry-run`。stdout 只输出一个 JSON 对象，`schema_version` 为 1，诊断写入 stderr。脚本应先检查退出码。

| 退出码 | `status` | 含义 |
| --- | --- | --- |
| 0 | `matched` | 至少一条原始文件变更命中选择器 |
| 0 | `no_match` | 没有原始文件变更命中 |
| 1 或 2 | `error` | 执行失败（1）或参数错误（2），请查看 `stage` 和 stderr |

- `scope.refs` 是导出参数，`scope.effective_refs` 是本地导出流中的引用以及选中的直接指向文件对象的标签，均使用重命名前的名称。预演不会拉取远端或迁移远端跟踪引用。`--refs REF` 和 `--ref REF` 每次接收一个值，可重复。显式指定引用会替换默认的 `--all` 并启用部分改写。如果脚本要求指定引用，**组装命令前先拒绝空列表**。完全省略引用参数会选择全部引用。
- `counts.total` 按导出流中的文件变更计数，包含删除和跨提交的重复修改。复制或重命名记录任一路径命中就算一次。`counts.matched` 是反选前命中数，`counts.selected` 是反选后选中数，均在改名和 blob 过滤前统计。没有路径选择器时默认全部命中。这些数字不能预测多少提交 ID 会改变。`--analyze-json` 仍用于仓库分析。
- 从 1.2.0 起，按范围预演时还要检查可选的顶层字段 `inherited_path_changes`。它统计导出流中没有对应变更、但会被移动或删除的继承条目。字段缺失表示零。即使状态是 `no_match`，选中提交的文件树也可能改变。预演跳过导入和最终校验。
- `--path docs/secret.md` 按字节前缀匹配，也会选中 `docs/secret.md.bak`。精确选择单文件请用上表中的首尾锚定正则，选择目录请带上结尾的斜杠。

进程成功退出后，先核对 `schema_version`、请求的引用和实际导出的引用，再用 `counts.matched > 0` 判断导出记录是否命中目标。启用 `--invert-paths` 时，若 7 条变更全部未命中，反选会选中 7 条，状态为 `no_match`。若 7 条全部命中，反选会选中 0 条，状态为 `matched`。决定是否改写前还要单独核对继承路径的影响。

### 在 main 上只保留最新的数据快照

在项目根目录构建脚本指定的 1.3.1 版本，再运行 [POSIX shell 示例](filter-repo-rs/examples/keep-latest-data.sh)。需要 Git 2.23 或更高版本，源仓库应可信，且 main 包含已跟踪的 `data/` 目录。

```sh
cargo build --release --locked
sh filter-repo-rs/examples/keep-latest-data.sh "$PWD/target/release/filter-repo-rs" /path/to/source
```

脚本创建一次性完整克隆，预演并改写本地 `main`，再通过一次提交恢复整个受跟踪目录。它会检查根文件树哈希是否一致，以及 `data/` 是否只剩一次变更。stdout 给出预演结果，最终成败以脚本退出码为准。克隆路径在 stderr 中，可供检查。包括 `origin/main` 在内的其他引用仍保留旧历史。脚本不会推送。

1.3.1 的示例在预演和正式改写时都用 `--config /dev/null` 指定空配置，忽略 `FILTER_REPO_RS_CONFIG` 和仓库中的 `.filter-repo-rs.toml`，受跟踪的配置文件仍原样保留。普通 CLI 的配置查找方式不变。脚本会保留空提交，因此历史中只有 `data/` 的仓库也能恢复最新快照。

## 快速示例

### 清除泄露的密钥

```sh
# 在一次性克隆外编写替换规则 (../secrets.txt)
#    API_KEY_12345==>REDACTED
#    regex:password\s*=\s*"[^"]+==>[REMOVED]

# 先检查本地预演结果。敏感模式下正式改写会从 origin 拉取引用。
filter-repo-rs --dry-run --replace-text ../secrets.txt --sensitive --write-report
```

核对预演结果后，在一次性克隆里执行正式改写。备份包仍包含原始历史。

```sh
filter-repo-rs --backup --replace-text ../secrets.txt --sensitive --write-report
```

### 自动检测潜在敏感信息

检测会扫描**本地所有可达历史**中的文件内容、提交消息和附注标签消息，不会拉取远端引用。从 1.2.0 起，检测时不允许同时指定引用、路径或文件对象筛选条件、独立目标、备份选项或 `--sensitive`。

以下两种扫描方式**任选一种**。即使带上 `--dry-run`，扫描成功后也会在源仓库创建私有草稿 `detected-secrets.txt`。工具会拒绝覆盖已有草稿或写入 Git 已跟踪的路径。

需要结构化结果的库调用可以使用
`filter_repo_rs::detect::generate_report(&Options)`。它只扫描，不创建草稿也不输出进度。1.3.1 的 `filter_repo_rs::run(&Options)` 在检测模式下仍会写入草稿，终端输出由 CLI 负责。

```sh
# 使用内置规则
filter-repo-rs --detect-secrets --dry-run
```

也可以在扫描时加入自定义正则。

```sh
filter-repo-rs --detect-secrets \
  --detect-pattern 'ZZZ-CUSTOM-SECRET-[0-9]{4}' \
  --detect-pattern 'my_internal_token_[A-Za-z0-9_-]{16,}' \
  --dry-run
```

自定义正则包含捕获组时，扫描器取第一组，否则取整个匹配。第一组未参与匹配、捕获值为空、整次匹配为空或匹配值超过 4,096 字节时，扫描会停止，且不会生成新草稿。内置赋值规则会检查完整值。同一对象中的同一个值被多条规则命中时，按检测规则的先后顺序归属，分块读取不改变结果。

**如果扫描因对象超限而停止**，工具不会生成新草稿。每个文件对象、提交或附注标签的默认上限为 128 MiB，提交和标签的头部也计入大小。从 1.2.0 起，可通过 `FRRS_DETECT_MAX_OBJECT_SIZE` 设置正整数字节数，也可使用 `K`、`M` 或 `G` 后缀。使用自定义正则或内容无法安全分块时，可能需要将整个对象读入内存。内存充足时，可保留原扫描规则并调高上限后重试。

```sh
# 使用内置规则重试，仅将本次扫描的单对象上限调至 256 MiB
FRRS_DETECT_MAX_OBJECT_SIZE=256M filter-repo-rs --detect-secrets --dry-run
```

草稿可能含有仍然有效的密钥。请私下核对文件和消息两类规则，保留自动生成的头部注释，以便完整清除重叠匹配的内容。将草稿移到克隆外，再单独执行改写。

```sh
filter-repo-rs --replace-text ../detected-secrets.txt \
  --replace-message ../detected-secrets.txt --sensitive --write-report
```

### 仓库瘦身

```sh
# 先分析
filter-repo-rs --analyze

# 移除超过 10MB 的文件
filter-repo-rs --max-blob-size 10M --write-report
```

说明：`--analyze` 中依赖历史遍历的 blob/路径指标只统计可达对象；悬空/不可达对象会被跳过。

### 重构路径

```sh
# 提取子目录为新根
filter-repo-rs --subdirectory-filter src/frontend

# 将根目录移入子目录
filter-repo-rs --to-subdirectory-filter packages/core

# 批量重命名路径
filter-repo-rs --path-rename old/:new/
```

### 重写作者/提交者身份

```sh
# 方案 A: 使用 .mailmap 规则
# 格式: New Name <new@email> <old@email>
filter-repo-rs --mailmap .mailmap --write-report

# 方案 B: 使用显式规则文件
# author.txt / committer.txt: oldName==>newName
# email.txt: oldEmail==>newEmail
filter-repo-rs --author-rewrite author.txt \
  --committer-rewrite committer.txt \
  --email-rewrite email.txt \
  --write-report
```

说明：`--mailmap` 优先级更高。若传入 `--mailmap`，则会忽略
`--author-rewrite`、`--committer-rewrite`、`--email-rewrite`。

## 安全第一

| 参数             | 用途                     |
| ---------------- | ------------------------ |
| `--backup`       | 重写前创建带时间戳的备份 |
| `--dry-run`      | 在本地预演过滤，保持引用、工作树和正式映射不变 |
| `--preview-json` | 预演并向 stdout 输出选择器命中和范围 |
| `--dump-streams` | 显式保存可能含敏感信息的原始和过滤后导出 |
| `--write-report` / `--write-report-json` | 保存摘要统计及路径样本 |
| `--sensitive`    | 全量改写时默认在隔离仓库中拉取 origin 的引用  |
| `--path-compat-policy` | Windows 路径兼容策略（`sanitize`、`skip`、`error`） |
| `--detect-secrets` | 检测可达历史中的潜在敏感信息 |

### 1.2.0 的可靠性改进

从 1.1.0 升级后，请先核对每条命令的作用范围，了解以下安全检查，再运行已有脚本。

- CLI 和 `filter_repo_rs::run(&Options)` 都拒绝同时使用 `--no-data` 和 `--replace-text`，预演也一样。需要替换文件内容时，请去掉 `--no-data`。
- 安全检查失败或规则文件无法读取时，工具会在备份、拉取或迁移引用之前停止。相对的 `--backup-path` 从源仓库目录解析。
- Rust 调用者用 `Options.refs` 指定具体引用时，工具自动启用部分改写。默认的 `["--all"]` 表示全量改写。要复现 CLI 显式传入 `--refs --all` 的行为，请同时设置 `partial = true`。即使启用 `--sensitive`，部分改写也只处理本地范围。只有全量敏感改写才会在隔离仓库中拉取远端，可用 `--no-fetch` 关闭。标签指向不一致或分支发生分叉时会停止。
- 按默认策略裁剪提交时，单纯改名会保留独立根提交、合并父节点顺序和原有空提交。更新引用前，工具会检查检出是否会覆盖未跟踪文件、被忽略的文件或新建的备份包。在不区分大小写的卷上，还会检查等价的 Unicode 文件名。遇到这些冲突、路径或引用目标有歧义、导入结果不完整时，即使使用 `--force` 也会停止改写。强制重置仍可能丢弃已跟踪文件的本地修改。
- 按路径筛选后，若剪枝使其他父节点都已包含在首父历史中，空合并可以折叠到首父提交。仍有独立分支历史或合并自身改动时，工具会保留合并。可用 `--no-ff` 或 `--prune-degenerate never` 保留退化合并。
- 改写期间请勿同时向克隆写入或手动清理对象。如果 Git 后台维护在导入时移除了空的松散对象目录，工具可以重建该目录并重试一次。
- 按大小或 ID 删除文件对象时，选中范围内直接或间接指向它的标签也会移除。请核对警告和 JSON 报告中的 `summary.blob_tags_removed`。文本替换会让标签指向新内容。直接指向文件对象的标签没有对应文件名，单独使用路径条件无法匹配它。选中直接指向目录树的标签时，工具会停止。
- [敏感信息检测](#自动检测潜在敏感信息)遇到历史不完整、规则无法安全表示或对象超限时会停止。草稿上限为 10 万个不同匹配值，每个值最多 4,096 字节，匹配内容合计最多 32 MiB。
- 需要按顺序执行自定义替换时，请使用单独的规则文件。文件与消息规则均支持 LF 和 CRLF。敏感模式会识别 UTF-8 BOM，拒绝带 UTF-16 或 UTF-32 BOM 的规则文件。
- 范围改写会在边界处处理从父提交继承的路径。范围外的祖先保持不变。即使同时替换文本，大小校验仍会检查继承的原始对象。未被规则改动的合法 Unix 文件名会原样保留，包括制表符和换行符。Windows 路径报告也会统计被跳过或修正的继承条目。若按路径移除的内容仍被选中的标签引用，敏感模式会停止。请核对标签，按需使用对象 ID 或内容替换规则。
- 改写可能剥离提交签名、标签签名及合并提交内嵌的标签。请查看标准错误输出，单独保留原始签名历史，验证新历史后按需重新签名。

### 大仓库处理

只有一条非空字面量规则且替换前后**字节数相等**时，超过 8 MiB 的文件对象可以直接流式替换，无需完整的中间副本。变长替换、多条规则、自动生成的重叠脱敏规则和显式转储仍需预留临时空间。Git 子进程打包时仍可能占用较多内存。

**为预演文件预留空间。** 普通 `--dry-run` 不保存导出流。在 git/git 的 86,801 次提交快照上，目录改名加 `--dry-run --dump-streams` 后，额外磁盘占用峰值约为 10.9 GiB，再加 `--no-data` 后约为 160 MiB。实际用量取决于历史内容和打包方式。仅包含对象 ID 的流仍会暴露路径和提交消息。替换文件内容时必须读取对象正文。

**检查二进制文件和共享内容。** Rust 的 `--replace-text` 字面量规则会匹配含 NUL 的文件，替换字节可能破坏二进制格式。Python git-filter-repo 2.47.0 默认跳过前 8 KiB 含 NUL 的文件，可能留下匹配内容。删除目录后，其他路径仍引用的对象依然可达。请核验改写后的历史，另行处置备份、其他克隆和远端副本。

在同一仓库内改写路径和元数据时，若无需读取正文，工具会复用已有的文件对象 ID。报告和流转储保留原有导出行为。工具会流式处理大文件，跳过无法命中当前内容的字面量规则，同时保持规则顺序，前一次替换产生的内容仍可命中后续规则。正则和 glob 替换需要将整个对象读入内存，单对象上限为 500 MiB。调高 `FRRS_DETECT_MAX_OBJECT_SIZE` 只影响检测。

连续改写时，如果上次的 `commit-map` 达到 1 MiB，请预留足够的临时磁盘空间存放它的私有副本。工具会在改写前读完整个文件，只有在消息中发现可能的提交引用时才建立内存索引。

为降低峰值内存，工具会给 Git 子进程传入临时默认值。如果未设置 `core.packedGitWindowSize` 和 `core.packedGitLimit`，导出、导入和垃圾回收时会使用 `core.packedGitWindowSize=32m` 和 `core.packedGitLimit=192m`。如果这两项和 `core.deltaBaseCacheLimit` 都未配置，仅传递对象 ID 的导出和导入流程以及 GC 还会临时使用 `core.deltaBaseCacheLimit=32m`。需要传输文件内容时，导出和导入沿用 Git 的增量基对象缓存设置。GC 打包默认最多使用 4 个线程，每个线程的 `pack.windowMemory=32m`。已有 Git 配置优先。这些临时设置不会写入 Git 配置文件，也不限制所有进程的内存总量。

有关大仓库的校验方法，见[架构与失败边界](docs/rewrite-architecture.md)和[历史校验脚本](scripts/README_PERF.md)。
如需[对比两个版本](scripts/README_PERF.md#compare-two-builds)，给校验脚本传入 `--baseline` 和旧版可执行文件路径。脚本会先核对两边的历史，再报告耗时和峰值内存变化。

## 使用 1.3.1 的 Rust 库

1.3.1 使用 `filter-repo-core` 0.2.1，沿用 1.3.0 新增的 `run_plan`。示例只预演本地仓库，不改写历史。计数和警告由示例代码自行打印。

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

- `validated_rewrite_plan()` 固定源和目标仓库路径，读取替换、身份、mailmap 和文件对象 ID 规则。这个过程不会启动 Git 或写入仓库产物。之后修改选项或规则文件不会改变该计划。大型 ID 列表可能使用私有临时索引。
- 通过 `plan.source()`、`plan.target()` 和 `plan.as_plan()` 可查看绝对路径和归一化后的策略。`into_inner()` 会消耗计划并丢弃执行所需的输入，取出的策略不能传给 `run_plan`。
- `run_plan(plan)` 消耗计划，执行时检查仓库现状、解析引用并核对对象格式。已有的提交映射和可选调试流的内容也在此时读取。预演不会锁定历史。正式改写请使用独立克隆，重新核对规则和备份，另建一份计划。
- `RewriteResult` 返回统计、摘要、结构化警告，以及创建备份时的实际文件路径。`commit_map.iter()` 返回原提交 ID 和可选的新 ID，被裁剪的提交对应 `None`。`ref_map` 记录引用名称变化。预演时两份映射均为空。
- `run(&Options)` 每次改写都会重新建计划，返回类型保持 `FilterRepoResult<()>`。两个库入口都不会打印或询问确认。遇到需要确认的旧标记，库调用会停止改写。显式请求的报告和流转储仍会写入文件。只读检查可以使用 `analysis::generate_report` 或 `detect::generate_report`。
- 可通过 `FilterRepoError::application_stage()` 获取已记录的失败阶段。失败后请检查工作树、引用和可能存在的恢复记录，再决定是否重试。库默认关闭清理。

## 安装

运行 CLI 需要 Git。预编译包支持 Linux x64 GNU、macOS Apple Silicon 和 Windows x64 MSVC。请在 [v1.3.1 发布页](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.3.1) 下载对应的压缩包及 `SHA256SUMS`，解压前先[核对校验和](docs/CROSS-COMPILE-GUIDE.md#verify-downloads)。

使用稳定版 Rust 从 [crates.io 安装 filter-repo-rs 1.3.1](https://crates.io/crates/filter-repo-rs/1.3.1)。本地检出代码可直接[从源码构建](#从源码构建)。

```sh
cargo install filter-repo-rs --version '=1.3.1' --locked
git --version
filter-repo-rs --version
```

### 从源码构建

在项目根目录执行以下命令。在一次性克隆中测试构建结果时，请把示例中的 `filter-repo-rs` 换成刚构建的可执行文件的绝对路径。

```sh
cargo build -p filter-repo-rs --release --locked
./target/release/filter-repo-rs --version
```

<details>
<summary>交叉编译</summary>

```sh
# Bash 构建脚本需要 rsync
./scripts/build-cross.sh                    # 所有平台
./scripts/build-cross.sh x86_64-apple-darwin # 指定目标

# 或手动使用 cross
cargo install cross --git https://github.com/cross-rs/cross
cross build --target x86_64-unknown-linux-gnu --release --locked -p filter-repo-rs
```

| 平台                | 目标                        |
| ------------------- | --------------------------- |
| Linux x64           | `x86_64-unknown-linux-gnu`  |
| Linux ARM64         | `aarch64-unknown-linux-gnu` |
| macOS Intel         | `x86_64-apple-darwin`       |
| macOS Apple Silicon | `aarch64-apple-darwin`      |
| Windows x64         | `x86_64-pc-windows-msvc`    |

</details>

## 全部场景

<details>
<summary>1. 清除文件内容中的敏感信息</summary>

```sh
# ../secrets.txt - 支持字面值和正则
# SECRET_TOKEN==>REDACTED
# regex:(API|TOKEN|SECRET)[A-Za-z0-9_-]+==>REDACTED

filter-repo-rs --replace-text ../secrets.txt --sensitive --write-report
```

</details>

<details>
<summary>2. 清洗提交消息中的敏感信息</summary>

```sh
# ../messages.txt
# password==>[removed]

filter-repo-rs --replace-message ../messages.txt --write-report
```

提示：若要删除 `Co-authored-by` 尾注，可在 `messages.txt` 中加入规则 `regex:(?m)^\s*Co-authored-by:.*$==>`。

</details>

<details>
<summary>3. 重写作者/提交者身份历史</summary>

```sh
# .mailmap
Jane Doe <jane@company.com> <jane@users.noreply.github.com>

filter-repo-rs --mailmap .mailmap --write-report
```

```sh
# author-rules.txt / committer-rules.txt
old name==>new name

# email-rules.txt
old@email.com==>new@email.com

filter-repo-rs --author-rewrite author-rules.txt \
  --committer-rewrite committer-rules.txt \
  --email-rewrite email-rules.txt \
  --write-report
```

</details>

<details>
<summary>4. 移除大文件 / 仓库瘦身</summary>

```sh
# 按大小阈值
filter-repo-rs --max-blob-size 5M --write-report

# 跳过超限更新，保留上一版小文件
filter-repo-rs --max-blob-size 5M --keep-last-small-blob --write-report-json

# 按指定 blob ID
filter-repo-rs --strip-blobs-with-ids big-oids.txt --write-report
```

每行填写一个完整的 blob ID。SHA-1 仓库使用 40 位十六进制，SHA-256 仓库使用 64 位。源仓库和目标仓库的对象格式必须一致。若 Git 无法提供过滤所需的对象大小，工具会停止执行。

工具先筛选路径，再处理被过滤的文件更新。例如传入 `--path-rename src/:app/` 时，如果 `src/data` 的新版本超限，工具会在该提交中删除之前的 `app/data`。被排除的路径不会影响目标文件。

默认删除超过上限的文件路径，刚好等于上限的文件会保留。要沿用 Python git-filter-repo 的大小过滤行为，可加 `--keep-last-small-blob`。工具会跳过超限更新，沿用改写后首父提交中的文件版本。新建或此前已删除的路径仍然不存在。显式删除和 `--strip-blobs-with-ids` 仍会删除路径，选中范围内指向超限文件对象的标签也会移除。

该选项需要同时指定 `--max-blob-size`。由于历史内容可能继续可见，`--sensitive` 模式和相应预演均禁止使用。若跳过了文件更新，报告中的 `summary.oversize_updates_skipped` 会显示次数。多次更新可能引用同一个文件对象。

Rust 中的 `run(&opts)` 和 `opts.validated_rewrite_plan()` 默认删除超限路径。下面的预演只为这一次计划启用回退，1.2.0 的 `Options` 初始化代码无需增加字段。

```rust
use filter_repo_rs::{run_plan, FilterRepoResult, Options, OversizePolicy};

fn main() -> FilterRepoResult<()> {
    let opts = Options {
        max_blob_size: Some(5 * 1024 * 1024),
        dry_run: true,
        ..Options::default()
    };
    let plan = opts.validated_rewrite_plan_with_oversize_policy(
        OversizePolicy::KeepLastSmallBlob,
    )?;
    let result = run_plan(plan)?;
    println!("{}", result.summary.oversize_updates_skipped);
    Ok(())
}
```

如果程序要解析 CLI 参数，请用 `opts::parse_args_with_policy()` 获取选项和策略，再把策略传给上面的计划方法。旧接口 `opts::parse_args()` 只返回 `Options`，遇到 `--keep-last-small-blob` 会明确报错。

</details>

<details>
<summary>5. 批量重命名 tag/branch</summary>

```sh
filter-repo-rs --tag-rename v1.:legacy/v1.
filter-repo-rs --branch-rename feature/:exp/
```

</details>

<details>
<summary>6. 重构目录结构</summary>

```sh
# 提取子目录为新根
filter-repo-rs --subdirectory-filter frontend

# 将根移入子目录
filter-repo-rs --to-subdirectory-filter app/

# 重命名路径前缀
filter-repo-rs --path-rename old/:new/
```

</details>

<details>
<summary>7. 从历史中删除特定文件</summary>

```sh
# 单个文件
filter-repo-rs --path-regex '^secrets/production\.env$' --invert-paths

# 按 glob 模式
filter-repo-rs --path-glob "*.log" --invert-paths

# 匹配任意层级，包括仓库根目录
filter-repo-rs --path-glob "**/*.log" --invert-paths

# 按正则
filter-repo-rs --path-regex "^temp/.*\.tmp$" --invert-paths
```

`--path-glob` 中，`*` 和 `?` 不跨目录，`?` 匹配一个字节，`**` 可以跨目录。`**/` 中的斜杠可省略，因此 `**/main.rs` 也会匹配 `src/not-main.rs`。要精确选择各目录下名为 `main.rs` 的文件，请用 `--path-regex '(^|/)main\.rs$'`。

</details>

<details>
<summary>8. CI 健康检查</summary>

```sh
filter-repo-rs --analyze --analyze-json
```

分析时每个可达对象只统计一次，保留 Git 返回的路径。分析和检测将完整对象 ID 以二进制形式写入私有临时文件，只为当前 Git 查询生成文本 ID 列表。大仓库仍需为对象 ID、路径和批量查询元数据预留临时磁盘空间。分析时只读取提交和目录树的对象内容。

在 `.filter-repo-rs.toml` 配置阈值：

```toml
[analyze.thresholds]
warn_blob_bytes = 10_000_000
warn_commit_msg_bytes = 4096
```

</details>

## 备份与恢复

`--backup` 会先核对选中的本地源引用和包体，再将私有备份保存到新文件。按范围改写时，备份包含正向选中的分支或标签及其完整祖先。建议把备份放在两个仓库之外，在独立目录验证恢复。备份不包含未提交的改动、仓库配置或随后才拉取的远端提交。

```sh
# --backup 会接着执行正式改写。只需备份时请使用 Git。
git bundle create ../backup.bundle --all

# 恢复
git clone --mirror ../backup.bundle restored-repo.git
git -C restored-repo.git fsck --full
```

## 产物

每个任务请用独立完整克隆。普通同仓全量改写会移除 `origin`，CLI 默认清理 reflog 并执行 GC。显式指定 `--cleanup=none` 会跳过这两项清理。部分改写和跨仓库改写默认保留 `origin` 并跳过自动清理。直接使用 `Options::default()` 的库调用会保持清理关闭，只有显式设置 `cleanup` 后才会执行。未选中的引用、其他副本、远端、备份及保留的 reflog 仍可能访问原始数据。CLI 不会自动推送。

正式改写保留安全检查。旧标记需要人工确认时，关闭或重定向 stdin 会快速失败。遇到 Python git-filter-repo 的标记格式，请检查上次改写或使用新克隆。

工具会在检出后、清理前和报告成功前复核引用与 HEAD，并在实际发布的历史中核实要求排除的对象是否仍可达。若其他进程改动引用，工具会停止并保留恢复记录。引用事务中止后，只有确认仓库引用与 HEAD 已回到原状态，才会恢复先前的 `already_ran` 时间戳。

**失败后请停止后续任务。** 检出失败时，仅在引用和 HEAD 仍与本次发布结果一致时尝试恢复。启用安全检查时，工具还会尝试从原索引补回缺失的受控文件。GC 等后续步骤失败仍可能留下部分结果。若存在 `recovery.json`，请先确认没有正在运行的改写，核对 `git status`、`git show-ref --head` 和恢复记录，在独立克隆中重试。即使使用 `--force` 也无法覆盖未处理的恢复记录。

遇到磁盘空间不足时，检查仓库、临时文件和备份各自所在的卷。释放空间后，先核对引用和 HEAD，再判断能否重试。GC 失败时，新引用可能已经生效。确认结果前请保留备份和恢复记录。

正式改写使用 `.git/filter-repo/`。过滤预演的可选报告位于 `.git/filter-repo/preview/`，已有正式文件保持不变。预演和分析报告会先写入私有临时文件，再逐个替换旧报告。写入失败时，原位置可能仍是上次的报告。使用前请核对本次命令的退出码。

- `commit-map` — 旧提交 → 新提交映射。被裁剪的提交用与原 ID 等长的全零值表示。
- `ref-map` — 旧引用 → 新引用映射
- `already_ran` — 正式改写成功后写入的标记
- `recovery.json` — 更新引用前创建的私有记录，保存原始和预期的引用及 HEAD，失败时尽可能记录失败阶段，成功后删除。该文件只含元数据，恢复原始内容仍需备份。
- `previous-*/` — 私有归档目录，保存之前生成、本次改写不再生成的可选报告和 `ref-map`
- `report.txt` 或 `report.json` — 可选摘要及路径样本
- 路径样本显示重命名前的原始路径。文件既超限又命中排除对象 ID 时，两类样本都会记录。
  文本报告会转义控制字符，确保每条样本只占一行。
- `report.json` 顶层包含 `schema_version: 1`。`statistics.refs_rewritten`
  表示 `ref-map` 中的引用名称映射数量。
- `statistics.blobs_processed` 表示路径筛选前导出的文件对象数。
  原地改写生成报告时，可以直接对原始对象 ID 去重计数，无需导出文件内容。
  显式使用 `--no-data` 或仅按 ID 处理大小和排除列表时，导出内容数仍记为零。
- 1.3.1 的过滤报告 `report.json` 中，可选的 `warnings` 数组使用稳定代码。
  部分范围的敏感预演和正式改写都会记录 `partial_sensitive`。
  只有正式敏感改写需要拉取远端却找不到 origin 时，才会记录 `missing_origin`。
  `path_blob_tags` 提示按路径过滤后仍可通过标签访问原始数据。
  `dropped_blob_tags` 的 `count` 表示文件对象过滤规则移除的标签数。
  `commit_signatures`、`tag_signatures` 和 `embedded_merge_tags` 表示受影响的签名或合并提交内嵌标签。
  `commit_signature_check_unavailable` 表示本机 Git 无法报告已签名的提交。
  `dump_streams`、`blob_size_fallback` 和 `path_compatibility` 分别提示保存原始流、批量读取大小失败后改为按需查询，以及路径被修正或跳过。
  库调用者也可通过 `RewriteWarning::code()` 获取相同代码。
  警告条目不包含匹配内容、路径或命令诊断信息。
- `windows-path-report.txt` — Windows 路径兼容详情（当发生 sanitize/skip 时自动生成）

**请妥善保管这些文件。** 只有显式传入 `--dump-streams` 才会在相应目录下写入 `debug/fast-export.original` 和 `debug/fast-export.filtered`。两者都可能含密钥及被删除的内容。备份、旧版本导出和检测草稿也可能保留原始数据，Git 垃圾回收不会删除它们。分享前请逐个检查文件。

## 限制

- 选中的 Git Notes、包含空字节的消息和不支持的对象头会在更新引用前触发报错。使用 `--ref` 排除 Notes 会保留它们与旧对象 ID 的关联，需要单独迁移。启用 Git 标签标记时，每个保留的提交可在 committer 之后带有一行 `change-id`，其值由 1 至 245 个不含空格的可打印 ASCII 字节组成。调试导出流生成于该修正之前。
- 从首次正式改写起，工具会更新提交消息和附注标签正文中指向已导出提交的 ID，并参考上次的提交映射。建议使用完整 ID。短 ID 至少需要 7 位十六进制字符，且必须能唯一匹配。纯数字编号会原样保留，除非上下文明确指向提交，或与对应的完整 ID 成对出现。指向尚未导出的提交或不在可用映射中的 ID 可能保持原值。
  可识别的纯数字引用包括带引号的提交 ID、`Introduced in <id>`、`Follow-up to <id>`、提交链接和带日期的 Git 引用标题。在两点或三点修订范围中，含 A–F 的十六进制短 ID 也可帮助识别另一端的纯数字短 ID。若短 ID 看起来像日期，请明确写成 `commit <id>`。
  如果括号内的标题没有日期，工具会比对原提交标题，忽略空白差异和句末英文句号，匹配时才把该标题作为引用依据。
- 请保留子模块及 `.gitmodules` 的原路径，或将二者一并排除。可能导致配置失效的子模块移动会被拒绝。若使用文本规则修改 `.gitmodules`，请检查改动，并在改写后运行 `git submodule status`。
- 使用 `--replace-text` 时，工具会检查内容未变但路径被移动的继承文件。开启 `--sensitive` 后，还会检查原名保留的继承文件。如果替换规则命中，请将父提交历史纳入范围并重试。部分改写无法清除被排除的祖先中的内容。
- 合并简化策略仍在优化，复杂拓扑可能需手动处理
- 暂不支持增量处理（`--state-branch`）
- `--path-compat-policy` 当前仅在 Windows 主机上生效

## 致谢

本项目受 [git-filter-repo](https://github.com/newren/git-filter-repo)（[Elijah Newren](https://github.com/newren) 开发）启发 — Git 官方推荐的历史重写工具。

- **选择 git-filter-repo** — 需要最完整的功能
- **选择 filter-repo-rs** — 看重性能和内存安全

## 许可证

[MIT](LICENSE)

## 链接

- [GitHub](https://github.com/Cactusinhand/filter-repo-rs)
- [Issues](https://github.com/Cactusinhand/filter-repo-rs/issues)
- [Discussions](https://github.com/Cactusinhand/filter-repo-rs/discussions)
- [测试策略](TESTING.md)

---

<p align="center">
  <sub>Built with ❤️ and 🦀 by Cactusinhand</sub>
</p>
