---
name: h-cue-acceptance
description: >-
  H-Cue（AI工具箱）项目专属可复用自动验收 Skill。用于每次修复 Bug、新增功能或发版前，
  由 AI 自主编译、启动隔离版软件、操作真实 Windows 原生界面、校验剪贴板/状态文件/CLI/MCP、
  保留真机截图与实测报告，发现问题自行修复再复测。
---

# H-Cue 自动验收指南

本 Skill 让 AI 能够像真实用户一样启动并操作 H-Cue，用可执行脚本与程序断言替代口头汇报，同时把「真机实测」「模拟/单元测试」「无法自动验证」三类结果严格分开。

- **功能地图（单一事实源）**：[docs/feature-map.md](../../../docs/feature-map.md)
- **可执行验收脚本**：[scripts/verify_h_cue.py](./scripts/verify_h_cue.py)

---

## 铁律（违反任意一条均视为验收不通过）

1. **绝不碰用户正式数据与运行中实例**：实机 GUI 验收必须复制诊断版 EXE 到独立临时目录，并使用 `--isolated-diagnostics` 参数启动；脚本必须备份并在退出时恢复系统剪贴板。
2. **绝不把模拟当实测**：单元测试和构造状态必须标注为「自动化单测/模拟」；只有真实启动进程、真实发送窗口消息并核对桌面截图/剪贴板/文件/进程输出的才算「实机自动验收」；未实测项必须原样列出。
3. **绝不为通过验收降标**：禁止放宽窗口尺寸断言、删掉失败用例、或把真 Bug 改成“预期行为”。
4. **绝不擅自改产品功能或扩大权限**：验收过程中只修复真实 Bug 或补强测试断言；需要新增产品功能或权限边界时先与用户对齐。
5. **功能与用例强同步**：每次新增功能或修复 Bug 后，必须同步更新 `docs/feature-map.md` 与 `scripts/verify_h_cue.py`（或 Rust 单测），否则地图守卫检查会直接失败。

---

## 标准验收工作流

### 1. 运行全量自动验收（默认零额度消耗）

在项目根目录执行：

```powershell
python .agents/skills/h-cue-acceptance/scripts/verify_h_cue.py
```

脚本会自动依次跑完 5 层门禁，并把截图、日志、耗时与结构化结论归档到 `dist/acceptance/<timestamp>/`（最新结果同时写入 `dist/acceptance/latest/`）：

| 层级 | 名称 | 验证内容 | 是否消耗额度 |
| --- | --- | --- | --- |
| Layer 0 | 功能地图一致性守卫 | 校验 `docs/feature-map.md` 全部 `F01`–`F21` 是否均在验收注册表中登记，防止漏测漂移 | 否 |
| Layer 1 | Rust 全量单元测试 | 执行 `cargo test --locked`（词库、标点断行、布局命中、路由、六态灯、预热防重、调度/占用/发现/迁移/诊断） | 否 |
| Layer 2 | 诊断渲染基线检查 | 编译 `--features diagnostics` 并执行 `--render-diagnostics`，校验 12 张基线 PNG 存在、尺寸与像素精确合规 | 否 |
| Layer 3 | CLI & MCP 端到端实测 | 在隔离目录写入真实脱敏占用故障样本与降级样本，实跑 `--diagnose` 与 `--mcp` JSON-RPC 全工具，校验口径一致、脱敏、防越界、零副作用 | 否 |
| Layer 4 | 真机隔离 GUI 实测 | 启动独立进程 `--isolated-diagnostics --show`，真实驱动点击/切页/复制/菜单/开关/详情/复制排查信息/分支复制/丢弃副桌二次确认/空闲 436×436/优雅退出，抓拍真实桌面截图并核对剪贴板与落盘状态 | 否 |

常用可选参数：
- `--out <dir>`：指定证据输出目录。
- `--skip-build`：跳过重新编译，复用现有 `target/debug/promptbox_rust.exe`。
- `--only map,unit,diag,cli,gui`：按需只跑指定层级（用于修 Bug 后快速定位复测，最终交付必须跑全量）。
- `--live-quota`：附加执行 `--live-quota-png` 真实只读额度拉取截图（不发预热、不耗写作额度，需要本机已登录 CLI）。

### 2. 人工检查真机截图（视觉门禁）

脚本跑完后，**AI 必须用 `read_file` 亲自查看 `dist/acceptance/latest/gui/` 下的关键真机截图**，逐项确认程序无法替代的视觉质量：
- 文字无重叠、无乱码、无意外截断或越界；
- 按钮圆角、底栏五页签、任务行、详情时间线和二次确认弹窗排版整洁；
- 无黑框闪烁、无新增常驻多余面板、空闲额度页保持 436×436 紧凑尺寸。

### 3. 发现问题时的修复与复测闭环

1. 根据失败报告 `report.md`、`promptbox.log` 与截图定位根因。
2. 修复代码后，先把该 Bug 补成一条 Rust 单测或 `verify_h_cue.py` 断言，确保程序能永久拦住。
3. 重新运行**全量** `verify_h_cue.py` 直到 5 层全部 `PASS`，并重新核对最新截图。

### 4. 向用户交付验收结果

向用户汇报时，必须基于 `dist/acceptance/latest/report.md` 如实提供四部分信息：
1. **实机自动验收通过项**（附具体截图路径、剪贴板/CLI/MCP 实测值与耗时数据）；
2. **自动化单测与模拟覆盖项**（测试总数、新增回归用例）；
3. **明确未自动验证项**（如真实额度耗尽/自然回满、物理拖拽、在线外部浏览器跳转等，绝不伪造）；
4. **发现并修复的问题**（若有）以及复测后的前后对比。

---

## 专项实测（按需消耗少量真实额度，默认不执行）

当改动触及真实 Codex / Gemini CLI 协议、会话发现或 Git 副桌端到端执行时，经用户确认或额度充裕时可额外运行：

```powershell
# 真实隔离临时仓库 1 分钟 MD 预约（Codex / Gemini）
cargo test --lib live_gemini_md -- --ignored --nocapture
cargo test --lib live_short_md -- --ignored --nocapture
```

运行前务必确认不触碰用户正式仓库，且在报告中将其单独归入「受控真实额度实测」。
