# WindInput Local AI Fork (`feat/local-ai-wubi`)

基于 `huanfeng/WindInput` (`v0.134.0`) 的本地端侧 AI 增强分支，面向**纯静态 86 五笔单字流 + 拼音词组混输**场景。

## 核心改动

1. **混输单字按来源分流（`crates/wind-coordinator/src/handle_candidate.rs`）**
   - 在 `EngineType::Mixed`（如 `wubi86_pinyin`）且无临时热键覆写时，`apply_single_char` 分别按 `[schema.codetable].single_char` 与 `[schema.pinyin].single_char` 过滤。
   - 配 `[schema.codetable] single_char = true` + `[schema.pinyin] single_char = false`，即可原生实现「五笔只出单字、拼音照常出词组与整句」。

2. **原生本地 AI 直连客户端（`crates/wind-coordinator/src/ai_local.rs`）**
   - 通过 Windows Named Pipe（`\\.\pipe\rime-ai-v1`）直连本地 `rime-ai-daemon`（RTX 3060 CUDA + `Qwen3-1.7B-Q4_K_M`）。
   - `notify_commit` 走有界 `sync_channel` + 独立后台线程（主线程 < 5µs，零阻塞）；Daemon 未启动时 0.02ms 秒返并退避 1.5s，零卡顿降级回原版清风。
   - 设置环境变量 `WIND_AI_DISABLE=1` 可静默关闭全部 AI 能力。

3. **四项 AI 能力切入点（严守五笔单字零漂移）**
   - **上下文同步（`hook_events.rs`）**：在 `hook_after_key` / `hook_commit` 异步推送非密码框上屏文本（复用官方 `is_password_scope` 脱敏）。
   - **跨五笔上下文 AI 拼音重排（`handle_candidate.rs::apply_local_ai`）**：仅当无精确五笔码表命中时，结合前文重排前 6 条拼音候选。
   - **五笔空码单字容错救场（`handle_candidate.rs::apply_local_ai`）**：3~4 码空码时给出 `AI:<code>·<错因>` 候选（`CandidateSource::None`，不污染词频、不触发错误自动上屏）。
   - **`zv<描述>vv` 语义/偏旁反查（`handle_candidate.rs::apply_local_ai`）**：返回候选词及 86 五笔编码注释 `AI·<五笔码>`。
   - **AI 上下文智能联想续写（`handle_assoc.rs::maybe_enter_assoc`）**：在 `[input.association] kind = "smart"` 下，结合前 200 字上下文把预测短语置顶进原生联想窗（注释 `AI·续写`）。

## 增量编译与部署到便携版

```powershell
& "D:\git\WindInput\scripts\build-ai-portable.ps1"
```
