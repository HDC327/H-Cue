# H-Cue Intel Mac 极简预热守护程序开发方案

本文档用于指导在 Intel 芯片 Mac（`x86_64-apple-darwin`）上直接拉取本仓库后，完成极简无界面自动预热程序 `hcue-prewarm` 的改造、编译、验证与 `launchd` 常驻部署。

## 一、背景与目标

- **运行环境**：一台几乎不关机、不进入睡眠或休眠的 Intel 芯片 Mac（`x86_64-apple-darwin`），已登录官方 `codex` 与 `agy`（Antigravity）CLI。
- **核心职责**：专职执行 Codex、Gemini、Claude 三个额度池的自动预热巡检，在 5 小时窗口满额未激活时发送单次最小只读请求。
- **明确边界**：
  - 零 GUI、无悬浮窗、无菜单栏图标、无提示词/权益/任务预约功能。
  - 不做休眠/睡眠检测与唤醒补偿逻辑。
  - 不引入新的第三方 Rust 依赖，Mac 侧仅依赖 `serde_json`。
  - Windows 端原有程序（`promptbox_rust`）、单元测试与发版流程保持完整不变。

## 二、总体架构方案

采用 **「同仓库复用核心 + 新增独立跨平台二进制 `hcue-prewarm`」** 方案，直接复用现有的 `src/prewarm.rs` 与 `src/agy.rs`，不另起新仓库。

- **单点维护**：模型名（`PING_MODEL` / `MODELS`）、CLI 参数、回执校验、防重记录、30 分钟双层巡逻和早重置判定只保留一份源码，Windows 与 Mac 行为一致、不发生漂移。
- **极低依赖**：将 `windows-sys` 限定为 Windows 目标依赖后，macOS 构建只需编译 `serde_json` 与标准库，体积小、内存低、编译快。
- **零侵入 Windows 端**：所有平台差异通过 `#[cfg(windows)]` / `#[cfg(not(windows))]` 和一个小的 `hide_console` 辅助函数收敛，Windows 原有逻辑零改动。

```text
H-Cue/
├── Cargo.toml                  # 隔离 windows-sys，新增 hcue-prewarm 二进制
├── src/
│   ├── lib.rs                  # hide_console()、cfg(windows) task 模块、gh_executable 适配
│   ├── prewarm.rs              # 跨平台 executable()、hide_console()、reserved() 适配
│   ├── prewarm_tests.rs        # task::trigger 断言加 #[cfg(windows)]
│   ├── agy.rs                  # 跨平台 executable()、hide_console()、reserved() 适配
│   ├── main.rs                 # Windows GUI 保留，非 Windows 提供极简 stub main
│   └── bin/
│       └── hcue_prewarm.rs     # 新增：Intel Mac 极简无界面守护程序
└── docs/
    └── mac-prewarm-plan.md     # 本文档
```

## 三、逐文件精确改造清单

### 1. `Cargo.toml`

- 将 `windows-sys` 从 `[dependencies]` 移至 `[target.'cfg(windows)'.dependencies]`。
- 保留原有 Windows GUI 二进制 `promptbox_rust`（显式声明 `[[bin]]`），新增 `[[bin]] name = "hcue-prewarm"`。
- 不新增任何第三方 crate。

```toml
[dependencies]
serde_json = '=1.0.157'
png = { version = "=0.18.1", optional = true }

[target.'cfg(windows)'.dependencies]
windows-sys = { version = "=0.61.2", features = ["Win32_Foundation", "Win32_UI_WindowsAndMessaging", "Win32_UI_Input_KeyboardAndMouse", "Win32_UI_Shell", "Win32_Graphics_Gdi", "Win32_System_LibraryLoader", "Win32_System_Threading", "Win32_System_Memory", "Win32_System_DataExchange", "Win32_System_Ole", "Win32_Security", "Win32_UI_Accessibility", "Win32_UI_Controls_Dialogs", "Win32_UI_Shell_Common", "Win32_System_Com", "Win32_System_Power", "Win32_System_JobObjects", "Win32_System_SystemInformation"] }

[[bin]]
name = "promptbox_rust"
path = "src/main.rs"

[[bin]]
name = "hcue-prewarm"
path = "src/bin/hcue_prewarm.rs"
```

> 说明：`Cargo.lock` 在执行 `cargo test` 或 `cargo build` 时如因依赖表位置调整发生变动，需一并提交，保证双端后续仍可使用 `--locked`。

### 2. `src/lib.rs`

1. 条件导入 Windows `CommandExt`：
   ```rust
   #[cfg(windows)]
   use std::os::windows::process::CommandExt;
   ```
2. 新增跨平台命令隐藏控制台辅助函数（供 `lib.rs`、`prewarm.rs`、`agy.rs` 共用）：
   ```rust
   #[cfg(windows)]
   pub(crate) fn hide_console(cmd: &mut Command) -> &mut Command {
       cmd.creation_flags(0x08000000)
   }

   #[cfg(not(windows))]
   pub(crate) fn hide_console(cmd: &mut Command) -> &mut Command {
       cmd
   }
   ```
3. 条件编译 `task` 模块（绕开 `src/task/runner.rs` 中对 Win32 Job Object、`git.exe`、`ping.exe` 的硬依赖）：
   ```rust
   #[cfg(windows)]
   pub mod task;
   ```
4. 适配 `gh_executable()` 与 `get_remote()`：
   - `gh_executable()`：保留 `#[cfg(windows)]` 原逻辑；`#[cfg(not(windows))]` 直接返回 `PathBuf::from("gh")`。
   - `get_remote()`：将 `.creation_flags(0x08000000)` 替换为 `hide_console(&mut cmd)`。

### 3. `src/prewarm.rs` 与 `src/prewarm_tests.rs`

1. 移除顶层无条件 `use std::os::windows::process::CommandExt;`。
2. `spawn()` 中改用 `crate::hide_console(&mut cmd)`。
3. 将 `Action::Ping if crate::task::reserved(0)` 改为调用本地辅助函数：
   ```rust
   #[cfg(windows)]
   fn is_reserved() -> bool { crate::task::reserved(0) }

   #[cfg(not(windows))]
   fn is_reserved() -> bool { false }
   ```
4. 拆分 `executable()`：
   - `#[cfg(windows)]` 保持现有 npm 与 `PATH` 查找 `codex.exe` 的逻辑不变。
   - `#[cfg(not(windows))]` 实现查找顺序：
     1. 环境变量 `HCUE_CODEX_BIN`（若设置且为可执行普通文件）。
     2. 环境变量 `PATH` 中逐项查找 `codex`。
     3. 兜底检查 Intel Mac 常见目录：`/usr/local/bin/codex`、`/opt/homebrew/bin/codex`、`$HOME/.local/bin/codex`、`$HOME/.npm-global/bin/codex`、`$HOME/.volta/bin/codex`。
     4. 校验函数同时检查 `path.is_file()` 与可执行权限（`std::os::unix::fs::PermissionsExt` 检查 `mode & 0o111 != 0`）。
5. **`src/prewarm_tests.rs` 第 8 行**：
   ```rust
   #[cfg(windows)]
   assert!(crate::task::trigger(Some(view),1000).unwrap_err().contains("已满"));
   ```
   若遗漏此处，macOS 上执行 `cargo test` 会因 `crate::task` 未编译而报错。

### 4. `src/agy.rs`

1. 移除顶层无条件 `use std::os::windows::process::CommandExt;`。
2. `cli()` 中改用 `crate::hide_console(&mut cmd)`。
3. 将 `crate::task::reserved(i + 1)` 改为辅助函数：
   ```rust
   #[cfg(windows)]
   fn is_reserved(pool: usize) -> bool { crate::task::reserved(pool) }

   #[cfg(not(windows))]
   fn is_reserved(_pool: usize) -> bool { false }
   ```
4. 拆分 `executable()`：
   - `#[cfg(windows)]` 保持现有 `LOCALAPPDATA/agy/bin/agy.exe` 与 `PATH` 查找逻辑不变。
   - `#[cfg(not(windows))]` 实现查找顺序：
     1. 环境变量 `HCUE_AGY_BIN`（若设置且为可执行普通文件）。
     2. 环境变量 `PATH` 中逐项查找 `agy`。
     3. 兜底检查常见目录：`$HOME/.local/bin/agy`、`$HOME/.agy/bin/agy`、`/usr/local/bin/agy`、`/opt/homebrew/bin/agy`。
     4. 同样校验 `path.is_file()` 与 `mode & 0o111 != 0`。

### 5. `src/main.rs`

- 保留 Windows 端全部 GUI 代码（`render`、`native`、`sheet`、消息循环等）。
- 对顶层模块与原入口加 `#[cfg(windows)]` 条件编译（例如把主体包入 `#[cfg(windows)] mod app { ... }` 或给每个 Windows 专属 `mod` / `use` / `fn` 加 `#[cfg(windows)]`）。
- 提供非 Windows 极简入口：
  ```rust
  #[cfg(not(windows))]
  fn main() {
      eprintln!("H-Cue GUI is Windows-only. Please run `hcue-prewarm` instead.");
      std::process::exit(1);
  }
  ```
- 确保在 macOS 上直接执行 `cargo test` 和 `cargo build` 均无编译错误。

### 6. 新建 `src/bin/hcue_prewarm.rs`（约 150~200 行）

#### 命令行接口

- `hcue-prewarm probe [--data-dir <dir>]`
  - 单次只读探测 Codex、Gemini、Claude 三家的 CLI 路径与当前 5h / 周额度。
  - 绝不发送任何预热请求，用于验证 Intel Mac 登录态与网络联通性。
- `hcue-prewarm run [--data-dir <dir>] [--pools codex,gemini,claude]`（省略子命令时默认 `run`）
  - 默认开启全部三个池，也支持通过 `--pools` 指定子集（如 `--pools codex`、`--pools gemini,claude`）。

#### 数据目录与状态文件

- 默认数据目录：`$HOME/.h-cue-prewarm`，支持 `--data-dir <dir>` 或环境变量 `HCUE_DATA_DIR` 覆盖，启动时自动创建。
- 直接复用核心模块的同名文件：
  - Codex：`prewarm-last.txt`、`prewarm-observed.txt`、`prewarm-work/`
  - Gemini / Claude：`agy-0-last.txt`、`agy-0-observed.txt`、`agy-1-last.txt`、`agy-1-observed.txt`、`prewarm-agy-work/`
  - 单实例锁：`hcue-prewarm.lock`

#### 单实例锁（零新增依赖）

在 Unix 平台通过标准 C 接口 `flock` 实现非阻塞排他锁，异常退出或被杀死时由内核自动释放，无需清理陈旧锁文件：

```rust
#[cfg(unix)]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}
// LOCK_EX = 2, LOCK_NB = 4; 使用 File 的 AsRawFd 调用 flock(fd, LOCK_EX | LOCK_NB)
```

保持该 `File` 句柄存活至进程结束；若返回非 0，输出明确提示后以非零码退出，防止 `launchd` 或人工重复拉起多个守护进程。

#### 调度与退出

- **双线程独立循环**：Codex 线程与 AGY（Gemini / Claude）线程各自独立运行，避免一侧 CLI 超时阻塞另一侧。
- **复用核心节奏**：
  - 成功：直接依据 `Outcome.due` 计算等待秒数（沿用 30 分钟双层巡逻和重置后 `+5s` 触发），最小睡眠 1 秒。
  - 失败：累计失败次数，按 `prewarm::retry_delay(failures)`（60s / 300s / 900s / 1800s）退避重试，成功后清零失败计数。
- **优雅退出**：共享 `Arc<AtomicBool>` 停止标志，等待期间采用分段短睡（例如每次 500ms 检查一次 `stop`），收到停止信号时立即通知在途 `prewarm::run` / `agy::run` 取消子进程并等待线程回收。

> 可选：如需响应 `SIGTERM` / `SIGINT` 优雅退出，可在 Unix 下通过极简 `extern "C" { fn signal(...); }` 注册标志位写入函数，只做 `STOP.store(true, Ordering::Release)`（异步信号安全）。

#### 日志输出

- 单行简洁格式直接输出到 `stdout` / `stderr`（由 `launchd` 自动重定向到日志文件），不做复杂日志轮转：
  - 启动：`[ts] START pid=<pid> data_dir=<dir> pools=codex,gemini,claude`
  - 巡检：`[ts] codex ok five_used=12.0% week_used=34.0% sent=false next_in=1800s`
  - 触发回执：`[ts] codex PING session=<id> in=<n> cached=<n> out=<n>`
  - 错误：`[ts] agy err=<reason> retry_in=60s failures=1`

## 四、Intel Mac 环境排查与 `launchd` 常驻配置

### 开发前必跑的 5 条探测命令

在 Intel Mac 终端依次执行并记录输出：

```bash
uname -m
which codex
which agy
codex --version
agy usage --json
```

如 `codex` 通过 npm / nvm 安装，同时记录 `which node` 的路径（后续写入 `.plist` 的 `PATH`）。

### `launchd` 托管模板

将以下内容保存为 `~/Library/LaunchAgents/com.hcue.prewarm.plist`（将 `<USER>` 与实际二进制/目录路径替换为本机真实值）：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.hcue.prewarm</string>

    <key>ProgramArguments</key>
    <array>
        <string>/Users/&lt;USER&gt;/.local/bin/hcue-prewarm</string>
        <string>run</string>
        <string>--data-dir</string>
        <string>/Users/&lt;USER&gt;/.h-cue-prewarm</string>
    </array>

    <key>EnvironmentVariables</key>
    <dict>
        <key>HOME</key>
        <string>/Users/&lt;USER&gt;</string>
        <key>PATH</key>
        <string>/usr/local/bin:/Users/&lt;USER&gt;/.local/bin:/Users/&lt;USER&gt;/.agy/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
    </dict>

    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>

    <key>StandardOutPath</key>
    <string>/Users/&lt;USER&gt;/.h-cue-prewarm/stdout.log</string>
    <key>StandardErrorPath</key>
    <string>/Users/&lt;USER&gt;/.h-cue-prewarm/stderr.log</string>
</dict>
</plist>
```

> 若 `which node` 在 nvm 或其他自定义目录（如 `/Users/<USER>/.nvm/versions/node/vXX/bin`），务必把该目录一并加进 `EnvironmentVariables.PATH`。

### 加载、卸载与查看日志

```bash
# 首次加载并立即启动
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.hcue.prewarm.plist

# 查看运行状态
launchctl print "gui/$(id -u)/com.hcue.prewarm"

# 实时查看日志
tail -f ~/.h-cue-prewarm/stdout.log ~/.h-cue-prewarm/stderr.log

# 更新二进制后重启
launchctl bootout "gui/$(id -u)" ~/Library/LaunchAgents/com.hcue.prewarm.plist
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.hcue.prewarm.plist
```

## 五、Mac 端分步开发与验收清单

- [ ] 在 Intel Mac 拉取仓库并跑通上述 5 条前置探测命令，确认 `x86_64` 架构与 `codex` / `agy` 登录可用。
- [ ] 按第三节完成 `Cargo.toml`、`src/lib.rs`、`src/prewarm.rs`、`src/prewarm_tests.rs`、`src/agy.rs`、`src/main.rs` 改造。
- [ ] 新增 `src/bin/hcue_prewarm.rs`，实现 `probe`、`run`、单实例 `flock` 锁、双线程调度、优雅退出与单行日志。
- [ ] 运行 `cargo test`，确认 macOS 上所有非 Windows 专属测试全部通过。
- [ ] 运行 `cargo build --release --bin hcue-prewarm`，并用 `file target/release/hcue-prewarm` 校验架构为 `Mach-O 64-bit executable x86_64`。
- [ ] 运行 `./target/release/hcue-prewarm probe`，确认三家（Codex / Gemini / Claude）均能只读返回真实 5h/周额度。
- [ ] 前台运行 `./target/release/hcue-prewarm run` 观察至少一轮巡检输出，确认无异常退出、状态文件正确落盘、未重复触发。
- [ ] 安装到 `~/.local/bin/hcue-prewarm` 并通过 `launchctl bootstrap` 托管，确认 `tail -f ~/.h-cue-prewarm/stdout.log` 持续正常输出。
- [ ] 提交代码并推送（若 `Cargo.lock` 有变化一并提交），回到 Windows 端执行 `cargo test --locked` 与 `cargo build --release --locked` 回归确认无破坏。

## 六、关键坑点与双机协作注意事项

1. **双机防重预热**：Intel Mac 开启 `hcue-prewarm` 后，务必关闭 Windows 端 H-Cue 中 Codex、Gemini、Claude 三个池的「预热」开关（只读额度看板与提示词功能照常可用）。两台机器状态文件各自独立，同时开启可能导致同一窗口重复发请求。
2. **`launchd` 最小 `PATH` 与 Node shebang 问题**：`launchd` 启动进程时默认 `PATH` 极短。若 `codex` 是带 `#!/usr/bin/env node` 的 npm 脚本，即使通过绝对路径或 `HCUE_CODEX_BIN` 找到 `codex`，子进程环境若缺失 `node` 所在目录，仍会报 `env: node: No such file or directory`。解决方案是在 `.plist` 的 `EnvironmentVariables.PATH` 中显式补全 `node` 所在目录。
3. **AGY CLI 在 macOS 上的实测核对**：当前代码按 Windows 版 AGY CLI 行为设计（`agy usage --json`、`--settings`、`--agent ping-min` 及工作目录下的 `.agents/agents/ping-min.md`）。在 Mac 端实测时请重点核对：
   - `agy` 实际安装位置与可执行权限；
   - 是否依赖额外的环境变量才能读取登录态；
   - `ping` 参数与 `stream-json` 回执结构是否与 Windows 完全一致。
4. **`Cargo.lock` 同步**：把 `windows-sys` 挪入 `[target.'cfg(windows)'.dependencies]` 后，两平台解析出的依赖关系一致，但首次改动后请同步更新并提交 `Cargo.lock`，避免 Windows 或 Mac 执行 `--locked` 构建时报错。
