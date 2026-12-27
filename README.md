# AI工具箱

**H-Cue — Minimal AI Toolbox**

一个用 Rust 和 Windows 原生 API 写的小工具。常驻任务栏边缘，鼠标一放上去就显示提示词、额度与独立权益入口，不占用全局快捷键，点击即复制。适合 Codex、Claude Code、Cursor、Antigravity、Trae 等日常协作场景。

[下载 Windows 绿色版](https://github.com/HDC327/promptbox-rust/releases/latest)

![任务栏胶囊](assets/capsule.png)

![界面预览](assets/preview.png)

## 使用方法

1. 下载 Release 中的 Windows x64 ZIP，解压到有写入权限的文件夹。
2. 双击 `PromptBoxRust.exe`。单文件运行，无需安装 Rust、Node.js 或 .NET。
3. 鼠标滑过任务栏胶囊自动展开悬浮窗，底部五个页签「需求 / 优化 / 验收 / 额度 / 权益」滑过即切，下次展开自动沿用上次所在页签。
4. 提示词页普通点击直接复制；按住 `Shift` 左键点击可将当前剪贴板内容与提示词拼装成一段写回剪贴板；移出约 350 毫秒自动收起。
5. 长按胶囊左右拖动可调整位置并自动记住；右键胶囊可以退出。

程序不会主动添加开机启动项。如需开机常驻，可自行把程序快捷方式放到 Windows 的 Startup（运行 `shell:startup`）文件夹。

## 额度看板、智能路由与任务栏状态灯

- **同页实时看板**：「额度」页一屏展示 Codex、Gemini、Claude 三家的 5 小时与本周剩余比例、回满倒计时及周剩余时间刻度竖线；周消耗明显快于剩余时间时标出琥珀色「偏快」，并在顶部给出一行切换建议。
- **查询与预热解耦**：无论某池自动预热开关是否开启，都会照常只读刷新并显示真实额度；右侧「预热开 / 关」按钮仅控制满额未激活窗口是否发送单次最小只读短请求。
- **五态胶囊信号**：任务栏胶囊圆点按优先级提示连接异常（珊瑚红）、额度 ≤ 15%（琥珀黄）、刚重置回满（青蓝，查看额度页后消退）、预热连接正常（翠绿）、全部关闭（浅灰）。
- **内置权益直达**：「权益」页直接内置 Google Flow、Gemini App（优先启动本机客户端）、Search AI Mode、AI Studio、Stitch、Gemini Notebook 六个独立算力入口，不随提示词同步覆盖。
- 仅使用账号已有订阅额度，Antigravity 请求显式关闭额外积分，不读取聊天日志、不碰明文凭据；所有本机状态文件（开关、快照、尝试时间）均保存在 EXE 同目录。

## 版本更新（v1.1.0）

- 底部升级为「需求 / 优化 / 验收 / 额度 / 权益」五页签，新增 `Shift + 左键` 剪贴板拼装复制。
- 「额度」页同屏展示三家 5 小时与本周剩余水位、周消耗配速刻度与单行算力路由建议；只读刷新与预热开关彻底解耦。
- 任务栏胶囊升级五态灯色（红 / 琥珀 / 青蓝 / 绿 / 灰），零弹窗打扰。
- 「权益」页内置六个独立算力池入口（`Gemini App` 优先拉起本地客户端），提示词 `[p09]` 替换为外部生图协作指令。

## 词库与 Git 同步

安装包内附 `PROMPTS.md`，即使离线也能使用。词库是普通 Markdown，按需求、优化、验收三个用途分类，提示词正文保留原文并支持多行。

- 默认同步本公开仓库 main 分支的 `PROMPTS.md`。
- 同步需要安装 [GitHub CLI](https://cli.github.com/) 并完成授权；私有仓需有该仓库的读取权限。没有 GitHub CLI 也可使用本地缓存。
- 使用自己的词库时，在 EXE 同目录创建 UTF-8 文本文件 `source.txt`，内容仅一行 `owner/repository`，对应仓库 main 分支的 `PROMPTS.md`。无需在文件里填写令牌或密码。
- 在 GitHub 修改词库，再点悬浮窗右上角「同步」。工具只拉取文件，不上传、不提交、不修改 GitHub 仓库。失败保留上次可用缓存。

词库格式：

```markdown
## 需求

### [p01] 提示词标题
<!-- prompt -->
提示词正文，可包含多行。
<!-- /prompt -->

## 优化

## 验收
```

请给每条提示词唯一的 ID，并完整保留正文起止标记。新版也兼容旧版的三个标题「开始前」「进行时」「完成后」；公开仓的内置词库保留旧标题以兼容已发布的旧版程序。

## 设计

- Rust + Win32/GDI 原生窗口，无 WebView、无 Node 运行时。
- 内置多尺寸 H 应用图标，支持 Windows 文件资源管理器及快捷方式。
- 深色悬浮面板、圆角抗锯齿、中文标点避头尾、两行预览。
- 区分全屏与置顶截图遮罩，避免操作其他窗口时主动隐藏胶囊。
- 只读 Git 拉取，缓存原子替换；不读取其他仓库文件、聊天记录或凭据明文。
- 本机文件 `source.txt`、`capsule-x.txt`、`promptbox.log` 均保存在 EXE 同目录，不随公开源码提交。

## 从源码构建

已在 Windows 11 x64 真机测试。需要 Rust MSVC 工具链和 Windows SDK（资源编译器 rc.exe，用于嵌入应用图标）。

```powershell
cargo test --locked
cargo build --release --locked
```

生成 `target/release/promptbox_rust.exe`。将其与 `PROMPTS.md` 放在同一个可写目录即可运行。

可选诊断版本（用于开发，非发行版）：

```powershell
cargo build --release --locked --features diagnostics
```

诊断版放到词库同目录后运行 `--self-test`，会执行只读 Git 验证和渲染预览，不修改远端。普通发行版不含 PNG 导出依赖。