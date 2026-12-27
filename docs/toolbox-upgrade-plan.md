# AI工具箱功能升级执行清单（极简演进版）

**目标**：将 AI 工具箱升级为「需求 / 优化 / 验收 / 额度 / 权益」五页签非抢焦原生悬浮面板（单 EXE、零外部运行时、只读不碰凭据、零额外算力开销），每完成一步立即在此文件勾选 `- [x]`。
**第一验收红线**：本机三家（Codex、Gemini、Claude）额度拉取结果与官方 CLI 原始输出 1:1 准确一致。

## 分步执行与打卡

- [x] **步骤 1：词库与解析器升级**（`PROMPTS.md`、`src/lib.rs`、`src/tests.rs`）
  - 将「需求」分类下的 `[p09]` 替换为 `你写生图词，我自己生图`（采用已确认的两段外部生图协作正文）。
  - 扩展词库解析支持可选 `## 权益` 章节（完全兼容不含此章节的旧版 `PROMPTS.md`）。
  - 链接字段仅放行 `https://` 网址与内置受控标识 `app://gemini`（拒绝任意本地路径或脚本），内置 6 张在线权益卡片（Google Flow、Gemini App、Google Search AI Mode、AI Studio、Google Stitch、Gemini Notebook）。
  - 补齐 `Shift + 左键点击` 剪贴板拼装纯函数与前台窗口感知页签映射逻辑（编码/终端、浏览器/设计、未知进程及手动切换锁定），跑通单元测试。

- [x] **步骤 2：额度只读查询解耦、口径换算与算力路由**（`src/quota.rs`、`src/prewarm.rs`、`src/agy.rs`、`src/prewarm_tests.rs`）
  - 将「只读拉取三家额度」与「各池自动预热开关」解耦：关闭预热时照常只读拉取并展示真实剩余额度，且零短请求发送；开启预热时保留既有安全触发与去重保护。
  - 统一剩余百分比口径：Codex 将官方 `usedPercent` 换算为 `(100.0 - usedPercent).round().clamp(0.0, 100.0)`；Gemini 与 Claude 将官方 `remaining_fraction` 换算为 `(remaining_fraction * 100.0).round().clamp(0.0, 100.0)`。
  - 实现 5 小时倒计时、周重置本地星期、7 天周期剩余时间比例刻度与 `偏快`（落后剩余时间 ≥ 15 百分点）判定、异常大白话映射（`未安装 CLI`、`登录已过期`、`未登录`、`查询超时`、`数据已过期`）、单行算力路由建议器（`Smart Quota Router`）、本地快照 JSON 持久化与单元测试。

- [x] **步骤 3：胶囊五态指示灯与回血消退（已按极简原则精简）**（`src/quota.rs`、`src/render.rs`、`src/main.rs`）
  - 按用户反馈彻底移除「前台窗口感知自动切页」和「后台 CLI 进程轮询 / 完工呼吸脉冲」，删除 `ToolHelp` 依赖 feature 与 `OWN_CHILD_PIDS` 注册表，胶囊回归干净五态灯：珊瑚红 `#ff7c82` > 琥珀黄 `#f2b866` > 青蓝 `#65cce6` > 翠绿 `#68dfa0` > 浅灰 `#adb6c5`。

- [x] **步骤 4：五页签原生 GDI 渲染与交互接线**（`src/render.rs`、`src/main.rs`、`src/native.rs`）
  - 6 个权益入口改为内置常量 `BUILTIN_BENEFITS`，不再与 `PROMPTS.md` 或任何外部仓库同步（解析器仍平滑忽略旧文件中的 `## 权益` 章节）。
  - 展开面板直接沿用上次停留页签，不自动抢切；`Shift + 左键` 拼装复制、单行算力路由建议、30 分钟巡逻与 3 分钟静默刷新均保留。

- [x] **步骤 5：全量测试与诊断截图检查**
  - 已运行 `cargo test --locked` 52/52 全绿、`cargo check --locked --features diagnostics` 零警告零错误；五页签与额度/权益渲染截图已核验通过。

- [x] **步骤 6：真机额度 1:1 准确对账与真机交互验证**
  - 同一时刻采集官方 `codex` RPC、`agy usage --json` 与工具箱实时结果 1:1 吻合；全关预热零发送验证通过；真机桌面非抢焦展开、普通复制、`Shift + 左键` 拼装、点击 `Gemini App` 启动本机客户端均实测通过。

- [x] **步骤 7：正式版构建与文档整理**
  - 瘦身后 `cargo build --release --locked` 产出 `503.5 KB`（515,584 字节）单 EXE；`README.md` 已更新副标题 `H-Cue — Minimal AI Toolbox`（中文名「AI工具箱」不变）；未 `git push`、未发布 Release。
