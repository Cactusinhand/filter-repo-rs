# filter-repo-rs 多平台交叉编译指南

本文档介绍如何为 `filter-repo-rs` 构建适用于不同操作系统与架构的二进制文件，并给出最常用的快速构建入口。

## 一键构建

优先使用仓库内置脚本：

```sh
# Linux/macOS：构建全部目标
./scripts/build-cross.sh

# Linux/macOS：仅构建部分目标
./scripts/build-cross.sh x86_64-unknown-linux-gnu x86_64-apple-darwin
```

```cmd
REM Windows：构建全部目标
scripts\build-cross.bat

REM Windows：仅构建部分目标
scripts\build-cross.bat x86_64-pc-windows-msvc
```

## 本地交叉编译目标

- Linux: x86_64, ARM64（glibc 与 musl 变体）
- macOS: x86_64（Intel）、aarch64（Apple Silicon）
- Windows: x86_64、ARM64（MSVC）

常用 target 三元组：

- Linux: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`
- macOS: `x86_64-apple-darwin`, `aarch64-apple-darwin`
- Windows: `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`

## 环境准备

1) Rust 工具链（stable）

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
```

2) cross 工具（多数 Linux 交叉编译使用）

```sh
cargo install cross --git https://github.com/cross-rs/cross
```

3) Linux 和 macOS 的构建脚本通过 `rsync` 将每个目标的二进制文件复制到 `target/releases/`。请先用 `rsync --version` 检查它是否可用。

4) Docker（cross 默认使用）

## 快速构建

首选使用脚本：

```sh
# Linux/macOS
./scripts/build-cross.sh

# Windows (cmd)
scripts\build-cross.bat
```

或直接使用 cross/cargo：

```sh
# Linux targets
cross build --target x86_64-unknown-linux-gnu --release --locked -p filter-repo-rs
cross build --target aarch64-unknown-linux-gnu --release --locked -p filter-repo-rs

# macOS targets（需在 macOS 上构建）
cargo build --target x86_64-apple-darwin --release --locked -p filter-repo-rs
cargo build --target aarch64-apple-darwin --release --locked -p filter-repo-rs

# Windows targets
cross build --target x86_64-pc-windows-msvc --release --locked -p filter-repo-rs
cross build --target aarch64-pc-windows-msvc --release --locked -p filter-repo-rs
```

## 产物与验证

- 产物重命名复制到 `target/releases/`。脚本按锁文件构建，只有全部指定目标构建并复制成功时返回 0。遇到失败，请检查本次构建摘要，目录内可能留有上次的产物。
- CI 产物通常为 Linux/macOS 的 `.tar.gz` 与 Windows 的 `.zip`
- 使用脚本验证：

```sh
./scripts/verify-build.sh
```

验证脚本检查识别到的二进制文件，跳过其他平台的运行测试。目录中没有可识别的产物、文件为空、非 Windows 产物缺少执行权限，或本机目标的 `--help` 执行失败时，脚本会返回非零状态。脚本不会修改文件权限。

<a id="verify-downloads"></a>

## 验证预编译包 · Verify downloads

Download `SHA256SUMS` and your archive from the [same release](https://github.com/Cactusinhand/filter-repo-rs/releases/tag/v1.3.1). Compare the entire SHA-256 value for that filename before unpacking. Stop if it differs.

从同一发布页下载校验清单和对应压缩包，保存到同一目录。核对文件名和完整的 SHA-256 值，若不一致请停止安装。

Use an empty directory for the v1.3.1 checks below. Since v1.1.0 the archive filenames have stayed the same, but the executable inside no longer has a target suffix. Update extraction commands written for v1.0.5.

以下步骤在空目录中验收 v1.3.1。从 v1.1.0 起，压缩包文件名保持不变，包内可执行文件名去掉了平台后缀。沿用 v1.0.5 的脚本时，请同步修改解包命令。

| Platform | Archive | Executable |
| --- | --- | --- |
| Linux x64 GNU | `filter-repo-rs-x86_64-unknown-linux-gnu.tar.gz` | `filter-repo-rs` |
| macOS Apple Silicon | `filter-repo-rs-aarch64-apple-darwin.tar.gz` | `filter-repo-rs` |
| Windows x64 MSVC | `filter-repo-rs.exe-x86_64-pc-windows-msvc.zip` | `filter-repo-rs.exe` |

Linux / macOS

```sh
# Set archive to the filename for your platform.
archive=filter-repo-rs-aarch64-apple-darwin.tar.gz
expected=$(awk -v name="$archive" '$2 == name {print $1}' SHA256SUMS)
actual=$(shasum -a 256 "$archive" | awk '{print $1}')
[ -n "$expected" ] && [ "$actual" = "$expected" ] || exit 1
tar -xzf "$archive" filter-repo-rs || exit 1
git --version || exit 1
version=$(./filter-repo-rs --version) || exit 1
[ "$version" = "filter-repo-rs 1.3.1" ] || exit 1
printf '%s\n' "$version"
```

On Linux, use `sha256sum "$archive"` in place of `shasum -a 256 "$archive"` if needed.

Windows PowerShell

```powershell
$archive = 'filter-repo-rs.exe-x86_64-pc-windows-msvc.zip'
$expected = Get-Content SHA256SUMS | ForEach-Object {
    $hash, $name = $_ -split '\s+', 2
    if ($name -eq $archive) { $hash }
}
if ((Get-FileHash -Algorithm SHA256 $archive).Hash -ne $expected) { throw 'Checksum mismatch' }
Expand-Archive -LiteralPath $archive -DestinationPath .\bin -ErrorAction Stop
$git = Get-Command git.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
& $git.Source --version
if ($LASTEXITCODE -ne 0) { throw 'Git version check failed' }
$version = .\bin\filter-repo-rs.exe --version
if ($LASTEXITCODE -ne 0 -or $version -cne 'filter-repo-rs 1.3.1') { throw 'CLI version check failed' }
$version
```

## CI 构建与发布

普通分支的拉取请求和推送至 `main` 会触发 CI。手动在分支运行 `Release Binaries` 可预检三种原生构建，只生成工作流产物。发布前请确认 Cargo 版本、示例脚本的版本检查和 CHANGELOG 中的版本一致，并等待该提交的 CI 通过。

推送 `v` 开头的版本标签会触发正式构建。三个平台均须构建成功且 CLI 版本与标签一致。工作流会从本次 Linux x64 发行包中提取可执行文件，分别对百万提交样本和 Git 官方仓库运行三次[大型历史验证](../scripts/README_PERF.md#ci-and-release-checks)。任一组失败都会阻止创建 GitHub Release。普通推送仍只执行小规模历史检查。需要提前验证时，在 `main` 手动运行 `History integrity and performance`。

验证通过后，发布作业检查压缩包成员，生成 `SHA256SUMS`，从 CHANGELOG 提取对应版本的说明，再创建 GitHub Release。crates.io 使用同一提交单独发布。先运行 `cargo package --workspace --locked` 验证两个包，等标签的全部检查通过后再上传。如需发布新的 `filter-repo-core` 版本，先发布核心包，确认注册表能够解析 CLI 指定的版本后，再发布 `filter-repo-rs`。详见[打包与兼容性说明](rewrite-architecture.md#compatibility-and-packaging)。

## Cargo 配置（摘录）

`.cargo/config.toml` 中包含常用链接器与优化项，例如：

```toml
[profile.release]
lto = true
codegen-units = 1
panic = "abort"
strip = true

[env]
RUSTFLAGS_x86_64_pc_windows_msvc = "-C target-feature=+crt-static"
RUSTFLAGS_aarch64_pc_windows_msvc = "-C target-feature=+crt-static"
```

## 常见问题

1) cross 安装失败：

```sh
cargo install cross --git https://github.com/cross-rs/cross
```

2) Docker 权限问题（Linux）：

```sh
sudo usermod -aG docker $USER
newgrp docker
```

3) macOS 交叉编译：建议在 macOS 本机构建，并安装 Xcode CLT：

```sh
xcode-select --install
```

## 相关文档

- `README.md`
- `docs/examples/filter-repo-rs.toml`

