# AI工具箱：Antigravity 双额度池
- [x] 官方 CLI 1.6.2 实测 usage --json，Gemini 与 Claude 独立组，返回 5h/week 和 reset_time。首次未使用可能无 reset_time；Gemini 未启动时显示滚动未来时间。
- [x] 实际短请求：Gemini Helium low、Claude Sonnet low；均 SUCCESS/exit 0/OK，无 tool step。各自从满额度降到约99%，重置 UTC 13:28:19、13:28:33；关闭额外积分。
- [x] 新建独立额度解析、状态与回执校验单元测试；先失败后实现。
- [x] 一次官方查询整合两池，独立状态与去重、30分钟巡逻、取消/超时，保留现有 Codex 逻辑。
- [x] 单一预热菜单提供 Codex/Gemini/Claude 独立开关和状态，现有胶囊灯汇总，改名 AI工具箱。保留同步、悬浮、分类、复制。
- [x] 运行全测试、release build、真实只读 probe、安装启动，读取日志确认两个池和 Codex 不重复发。区分未来真实刷新与模拟。仅本机，不公开发布。

真机本地：43/43 测试通过，正式 EXE 460288B；安装哈希与构建一致，进程连接 Codex、Gemini、Claude 三者，两个新池 sent=false；真实下一次恢复等待后续日志。
