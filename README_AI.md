# WindInput Wubi Single-Char + Builtin Typo Rescue Fork (`feat/local-ai-wubi`)

基于 `huanfeng/WindInput` (`v0.134.0`) 的五笔单字流增强分支：

## 核心改动

1. **混输单字与词频按来源独立分流（`crates/wind-coordinator/src/handle_candidate.rs`）**
   - **单字分流**：在 `EngineType::Mixed`（如 `wubi86_pinyin`）且无热键临时覆写时，`apply_single_char` 分别按 `[schema.codetable].single_char` 与 `[schema.pinyin].single_char` 过滤，原生支持「五笔纯单字 + 拼音出词组/整句」。
   - **词频分流**：混输读写词频分别遵循主方案（五笔）与次方案（拼音）开关。支持「五笔 100% 静态固定（不记频、不调序）+ 拼音独立开启词频学习与半衰期位置提升」，拼音调频仅在拼音候选子序列内部重排，绝不越级抢占五笔单字位置。

2. **纯内置五笔空码单字纠错（`crates/wind-coordinator/src/wubi_typo.rs`）**
   - **0 显存 · 0 后台进程 · < 0.4ms**，无需启动外部模型。
   - **严格触发条件**：仅当 3~4 码无精确五笔单字、后面也没有更长合法五笔编码、且无吃满整串的拼音词（真正“空字”）时介入；合法五笔单字 100% 零干扰。
   - **纠错覆盖**：QWERTY 同排隔壁键误触 > 上下排斜邻键误触 > 相邻两键换位 > 末笔识别码误判 > 多码/漏码兜底。
   - **双路上下文排序**：实时追踪桌面端光标前文 `preceding_text`（在 `hook_events.rs` / `message_handler.rs` 支持退格同步回删、切窗自动清空、密码框自动脱敏），联合清风内置逐字/词间 `assoc_bigram.txt` 与只读 mmap 万象语法模型（自动跟随配置的 `schema.pinyin.grammar.model`，支持 372 MB 完整版 `wanxiang-lts-zh-hans.gram` 热切换）+ 常用字表 + 码表单字词频综合打分，右侧注释标注 `纠:<正确码>·<错因>`。

3. **常用字模式（`General`）生僻字拦截补全（`crates/wind-coordinator/src/coordinator.rs`、`wubi_typo.rs`）**
   - 多级溢出分支不再绕过 `FilterMode::General` 顶出生僻字（修复如输入 `anytls` 时 `anyt` 顶出生僻字 `戉` 的问题）；空码纠错同步遵守常用字模式，仅输出《通用规范汉字表》常用字。

4. **GNU 工具链 8 MiB 主线程栈修复（`apps/service/build.rs`）**
   - 补齐非 MSVC 目标的 `--stack=8388608`，与官方 MSVC 版本一致，避免主题加载链栈溢出。

5. **可选外部本地大模型扩展（`crates/wind-coordinator/src/ai_local.rs`）**
   - 默认关闭（零探测、零开销）；仅当显式设置环境变量 `WIND_AI_ENABLE=1` 且启动本地 Daemon 时启用。

## 增量部署与还原

```powershell
# 一键替换正式安装版核心及完整版万象语法模型（需要 UAC 提权）
& "D:\git\WindInput\scripts\安装AI核心.bat"

# 一键还原官方原版 wind_input.exe
& "D:\git\WindInput\scripts\还原原版核心.bat"
```
