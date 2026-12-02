//! 纯内置五笔/码表空码单字纠错引擎（0 显存 · 0 后台进程 · < 0.5ms）。
//!
//! 触发时机：仅在码表/混输方案下敲出 3~4 码，且**既无精确码表单字、又无更长合法五笔后继、
//! 也无吃满整串的拼音候选**（即真正“空字”状态）时介入。平时合法五笔单字 100% 零干扰。
//!
//! 纠错覆盖（按盲打真实手滑频率分级）：
//! 1. **同排隔壁键误触**（横向滑偏，如 `kdjd -> kdjs` 啡、`wvpc -> wvpx` 侵）；
//! 2. **上下排斜邻键误触**（纵向滑偏，如 `f -> r/t/v/c`）；
//! 3. **相邻两键顺位颠倒**（左右手抢键换位，如 `mukg -> mugk` 赔、`dnv -> dvn` 万）；
//! 4. **末笔识别码误判**（前 2~3 码正确，末码在 86 识别码键位里错选，如 `ywcy -> ywcx` 讼）；
//! 5. **多码 / 漏码兜底**（前四类不足 4 个候选时补足）。
//!
//! 上下文排序：复用清风随包 `wanxiang-mini.gram`（只读 mmap，与拼音引擎共享物理页，0 额外内存）
//! + 光标前文 `preceding_text` + 常用字表 + 码表单字权重，在 0.3ms 内把最符合语境的单字顶到首位。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use wind_assoc::bigram::AssocBigram;
use wind_candidate::{Candidate, CandidateSource};
use wind_engine::EngineManager;
use wind_engine::pinyin::grammar::Grammar;
use wind_engine::pinyin::octagram::{OctagramConfig, OctagramGrammar};

/// 同排左右紧邻键（最高频手滑，排除 `z`）
const ROW_NEIGHBORS: &[(u8, &[u8])] = &[
    (b'q', b"w"),
    (b'w', b"qe"),
    (b'e', b"wr"),
    (b'r', b"et"),
    (b't', b"ry"),
    (b'y', b"tu"),
    (b'u', b"yi"),
    (b'i', b"uo"),
    (b'o', b"ip"),
    (b'p', b"o"),
    (b'a', b"s"),
    (b's', b"ad"),
    (b'd', b"sf"),
    (b'f', b"dg"),
    (b'g', b"fh"),
    (b'h', b"gj"),
    (b'j', b"hk"),
    (b'k', b"jl"),
    (b'l', b"k"),
    (b'x', b"c"),
    (b'c', b"xv"),
    (b'v', b"cb"),
    (b'b', b"vn"),
    (b'n', b"bm"),
    (b'm', b"n"),
];

/// 上下排物理斜邻键（排除 `z`）
const DIAG_NEIGHBORS: &[(u8, &[u8])] = &[
    (b'q', b"as"),
    (b'w', b"asd"),
    (b'e', b"sdf"),
    (b'r', b"dfg"),
    (b't', b"fgh"),
    (b'y', b"ghj"),
    (b'u', b"hjk"),
    (b'i', b"jkl"),
    (b'o', b"kl"),
    (b'p', b"l"),
    (b'a', b"qwx"),
    (b's', b"qwexc"),
    (b'd', b"wercxv"),
    (b'f', b"ertcvb"),
    (b'g', b"rtyvbn"),
    (b'h', b"tyubnm"),
    (b'j', b"yuimn"),
    (b'k', b"uiom"),
    (b'l', b"iop"),
    (b'x', b"asd"),
    (b'c', b"sdf"),
    (b'v', b"dfg"),
    (b'b', b"fgh"),
    (b'n', b"ghj"),
    (b'm', b"hjk"),
];

/// 86 五笔末笔识别码键位（横 gfd / 竖 hjk / 撇 tre / 捺 yui / 折 nbv）
const RECOG_KEYS: &[u8] = b"gfdhjktryuinbv";

/// 五笔全部合法键位（a-y）
const WUBI_KEYS: &[u8] = b"abcdefghijklmnopqrstuvwxy";

static TYPO_GRAMMAR: OnceLock<Mutex<Option<(PathBuf, Arc<OctagramGrammar>)>>> = OnceLock::new();
static TYPO_BIGRAM: OnceLock<Option<Arc<AssocBigram>>> = OnceLock::new();

fn lookup_neighbors(table: &[(u8, &'static [u8])], key: u8) -> &'static [u8] {
    table
        .iter()
        .find(|&&(k, _)| k == key)
        .map_or(&[], |&(_, v)| v)
}

fn is_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp)
}

/// 解析语法模型路径：优先使用配置指定的模型名，其次完整版 `wanxiang-lts-zh-hans.gram`，最后回退 `wanxiang-mini.gram`。
fn resolve_grammar_path(data_dir: &Path, preferred_model: Option<&str>) -> Option<PathBuf> {
    let gram_dir = data_dir.join("schemas/pinyin/grammar");
    if let Some(name) = preferred_model.map(str::trim).filter(|s| !s.is_empty()) {
        let p = gram_dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    for fallback in ["wanxiang-lts-zh-hans.gram", "wanxiang-mini.gram"] {
        let p = gram_dir.join(fallback);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 懒加载只读 mmap 语法模型（与拼音引擎共享操作系统页缓存，零额外物理内存；切换模型名时自动热换）。
fn get_typo_grammar(
    data_dir: Option<&Path>,
    preferred_model: Option<&str>,
) -> Option<Arc<OctagramGrammar>> {
    let dir = data_dir?;
    let path = resolve_grammar_path(dir, preferred_model)?;
    let cell = TYPO_GRAMMAR.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_path, g)) = guard.as_ref() {
        if *cached_path == path {
            return Some(Arc::clone(g));
        }
    }
    let cfg = OctagramConfig {
        weight: 1.0,
        baseline: 0.0,
        collocation_max_length: 4,
        collocation_min_length: 2,
        weak_extra_penalty: 0.0,
        rear_extra_penalty: 0.0,
    };
    match OctagramGrammar::open(&path, cfg) {
        Ok(g) => {
            tracing::info!(
                "wubi_typo loaded mmap grammar {} ({} units)",
                path.display(),
                g.unit_count()
            );
            let arc = Arc::new(g);
            *guard = Some((path, Arc::clone(&arc)));
            Some(arc)
        }
        Err(e) => {
            tracing::debug!("wubi_typo grammar unavailable ({}): {e:#}", path.display());
            None
        }
    }
}

/// 懒加载清风内置逐字/词间 Bigram 表（约 2MB 静态文本 + 行偏移二分，含 `~单字` 词内接续）。
fn get_typo_bigram(data_dir: Option<&Path>) -> Option<&'static Arc<AssocBigram>> {
    TYPO_BIGRAM
        .get_or_init(|| {
            let dir = data_dir?;
            let path = dir.join("assoc/assoc_bigram.txt");
            let text = std::fs::read_to_string(&path).ok()?;
            match AssocBigram::parse(text) {
                Ok(b) => {
                    tracing::info!(
                        "wubi_typo loaded assoc bigram {} ({} entries)",
                        path.display(),
                        b.len()
                    );
                    Some(Arc::new(b))
                }
                Err(e) => {
                    tracing::debug!("wubi_typo bigram unavailable: {e}");
                    None
                }
            }
        })
        .as_ref()
}

/// 候选编码变体（编码、错因标签、编辑距离先验分）
#[derive(Debug, Clone)]
pub(crate) struct CodeVariant {
    pub(crate) code: String,
    pub(crate) reason: &'static str,
    pub(crate) edit_bonus: f64,
}

/// 为空码生成邻键 / 换位 / 识别码 / 多漏码的候选编码列表（按优先级去重）。
pub(crate) fn generate_code_variants(raw: &str, include_len_edits: bool) -> Vec<CodeVariant> {
    let bytes = raw.as_bytes();
    if !(3..=4).contains(&bytes.len()) {
        return Vec::new();
    }

    let mut best: HashMap<String, (&'static str, f64)> = HashMap::with_capacity(64);
    let mut push = |code: String, reason: &'static str, bonus: f64| {
        if code == raw {
            return;
        }
        best.entry(code)
            .and_modify(|cur| {
                if bonus > cur.1 {
                    *cur = (reason, bonus);
                }
            })
            .or_insert((reason, bonus));
    };

    // 1. 同排隔壁键误触（最高频）
    for i in 0..bytes.len() {
        for &nk in lookup_neighbors(ROW_NEIGHBORS, bytes[i]) {
            let mut b = bytes.to_vec();
            b[i] = nk;
            if let Ok(s) = String::from_utf8(b) {
                push(s, "邻键", 3.4);
            }
        }
    }

    // 2. 上下排斜邻键误触
    for i in 0..bytes.len() {
        for &nk in lookup_neighbors(DIAG_NEIGHBORS, bytes[i]) {
            let mut b = bytes.to_vec();
            b[i] = nk;
            if let Ok(s) = String::from_utf8(b) {
                push(s, "邻键", 2.8);
            }
        }
    }

    // 3. 相邻两键顺位颠倒（左右手抢键换位）
    for i in 0..(bytes.len() - 1) {
        if bytes[i] == bytes[i + 1] {
            continue;
        }
        let mut b = bytes.to_vec();
        b.swap(i, i + 1);
        if let Ok(s) = String::from_utf8(b) {
            push(s, "换位", 2.7);
        }
    }

    // 4. 末笔识别码误判（前 2~3 码准确，末码为 86 识别码之一）
    let last_idx = bytes.len() - 1;
    for &rk in RECOG_KEYS {
        if rk == bytes[last_idx] {
            continue;
        }
        let mut b = bytes.to_vec();
        b[last_idx] = rk;
        if let Ok(s) = String::from_utf8(b) {
            push(s, "识别码", 1.5);
        }
    }

    // 5. 多打 1 码 / 漏打 1 码（可选兜底）
    if include_len_edits {
        for i in 0..bytes.len() {
            let mut b = Vec::with_capacity(bytes.len() - 1);
            b.extend_from_slice(&bytes[..i]);
            b.extend_from_slice(&bytes[i + 1..]);
            if let Ok(s) = String::from_utf8(b) {
                push(s, "多码", 0.7);
            }
        }
        if bytes.len() == 3 {
            for &k in WUBI_KEYS {
                let mut b = bytes.to_vec();
                b.push(k);
                if let Ok(s) = String::from_utf8(b) {
                    push(s, "漏码", 0.5);
                }
            }
        }
    }

    let mut out: Vec<CodeVariant> = best
        .into_iter()
        .map(|(code, (reason, edit_bonus))| CodeVariant {
            code,
            reason,
            edit_bonus,
        })
        .collect();
    out.sort_by(|a, b| {
        b.edit_bonus
            .partial_cmp(&a.edit_bonus)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.code.cmp(&b.code))
    });
    out
}

#[derive(Debug, Clone)]
struct ScoredRescue {
    text: String,
    code: String,
    reason: &'static str,
    score: f64,
}

/// 纯内置五笔空码单字纠错：返回最多 `limit` 条按上下文与字频排好的纠错候选。
pub(crate) fn rescue_empty_code(
    engine_mgr: &EngineManager,
    codetable_schema: &str,
    input: &str,
    preceding: &str,
    data_dir: Option<&Path>,
    grammar_model: Option<&str>,
    common_only: bool,
    is_common_fn: impl Fn(&str) -> bool,
    limit: usize,
) -> Vec<Candidate> {
    if codetable_schema.is_empty() || !(3..=4).contains(&input.len()) {
        return Vec::new();
    }
    if !input.bytes().all(|b| (b'a'..=b'y').contains(&b)) {
        return Vec::new();
    }

    let grammar = get_typo_grammar(data_dir, grammar_model);
    let grammar_ref = grammar.as_deref();
    let bigram = get_typo_bigram(data_dir);
    let ctx_tail: String = {
        let chars: Vec<char> = preceding.chars().collect();
        let start = chars.len().saturating_sub(6);
        chars[start..].iter().collect()
    };
    let (pre_ctx, last_ch_str): (&str, &str) = match ctx_tail.char_indices().next_back() {
        Some((idx, _)) => (&ctx_tail[..idx], &ctx_tail[idx..]),
        None => ("", ""),
    };
    let after_succs: Vec<&str> = if !last_ch_str.is_empty() {
        bigram
            .and_then(|b| b.lookup_after(pre_ctx, last_ch_str, true))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let pre_succs: Vec<&str> = if !pre_ctx.is_empty() {
        bigram
            .and_then(|b| b.lookup(pre_ctx))
            .map(|(_, s)| s)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut best_by_char: HashMap<String, ScoredRescue> = HashMap::new();

    let eval_variants =
        |variants: &[CodeVariant],
         best_by_char: &mut HashMap<String, ScoredRescue>,
         only_new: bool| {
            for v in variants {
                let res = engine_mgr.convert_with(codetable_schema, &v.code, 6);
                let mut rank = 0usize;
                for c in res.candidates {
                    if c.source != CandidateSource::CodeTable || !c.is_exact_code {
                        continue;
                    }
                    let mut ch_it = c.text.chars();
                    let Some(ch) = ch_it.next() else { continue };
                    if ch_it.next().is_some() || !is_cjk_char(ch) {
                        continue;
                    }
                    if only_new && best_by_char.contains_key(&c.text) {
                        continue;
                    }

                let common = is_common_fn(&c.text);
                if common_only && !common {
                    continue;
                }
                let common_bonus = if common { 2.0 } else { -3.5 };
                let freq_score = (c.weight.max(1) as f64).ln() * 0.65;

                // 路 A：清风内置逐字/词间 Bigram（覆盖词内接续 ~咖→啡、~诉→讼 与词间搭配 承担→赔偿、提起→诉讼）
                let mut bigram_bonus = 0.0f64;
                let pair_word = if !last_ch_str.is_empty() {
                    format!("{last_ch_str}{}", c.text)
                } else {
                    String::new()
                };
                if !pair_word.is_empty() && !pre_succs.is_empty() {
                    if let Some(pos) = pre_succs.iter().position(|w| w.starts_with(&pair_word)) {
                        bigram_bonus = bigram_bonus.max((9.5 - (pos as f64) * 0.45).max(3.5));
                    }
                }
                if !after_succs.is_empty() {
                    if let Some(pos) = after_succs.iter().position(|&w| w == c.text) {
                        bigram_bonus = bigram_bonus.max((8.0 - (pos as f64) * 0.4).max(3.0));
                    } else if let Some(pos) =
                        after_succs.iter().position(|w| w.starts_with(c.text.as_str()))
                    {
                        bigram_bonus = bigram_bonus.max((5.2 - (pos as f64) * 0.25).max(2.0));
                    }
                }

                // 路 B：万象语法模型（兼顾单字直接衔接与「尾字+候选字」双字词衔接）
                let gram_score = if let (Some(g), false) = (grammar_ref, ctx_tail.is_empty()) {
                    let s1 = g.query(&ctx_tail, &c.text, false);
                    let s2 = if !pre_ctx.is_empty() && !pair_word.is_empty() {
                        g.query(pre_ctx, &pair_word, false)
                    } else {
                        0.0
                    };
                    s1.max(s2)
                } else {
                    0.0
                };

                // 语境搭配权重最高：命中「喝咖→啡」「提起诉→讼」「承担→赔」「构成→侵」时一锤定音
                let total = bigram_bonus + gram_score * 1.8 + freq_score + v.edit_bonus + common_bonus
                    - (rank as f64) * 0.35;
                rank += 1;

                best_by_char
                    .entry(c.text.clone())
                    .and_modify(|cur| {
                        if total > cur.score {
                            cur.code = v.code.clone();
                            cur.reason = v.reason;
                            cur.score = total;
                        }
                    })
                    .or_insert_with(|| ScoredRescue {
                        text: c.text,
                        code: v.code.clone(),
                        reason: v.reason,
                        score: total,
                    });
            }
        }
    };

    // 先跑高频误触（邻键 + 换位 + 识别码）
    let primary_variants = generate_code_variants(input, false);
    eval_variants(&primary_variants, &mut best_by_char, false);

    // 若不足 3 个候选，再补充多码/漏码兜底（仅补新字，不覆盖首轮已命中字的高优先级错因）
    if best_by_char.len() < 3 {
        let extra_variants = generate_code_variants(input, true);
        eval_variants(&extra_variants, &mut best_by_char, true);
    }

    if best_by_char.is_empty() {
        return Vec::new();
    }

    let mut ranked: Vec<ScoredRescue> = best_by_char.into_values().collect();
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.code.cmp(&b.code))
    });
    ranked.truncate(limit);

    ranked
        .into_iter()
        .map(|r| Candidate {
            text: r.text,
            comment: format!("纠:{}·{}", r.code, r.reason),
            is_common: true,
            consumed_length: input.len(),
            source: CandidateSource::None,
            ..Default::default()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_neighbor_transposition_and_recog_variants() {
        let v = generate_code_variants("kdjs", false);
        // kdjs -> kdjd (d is right next to s on QWERTY row)
        let kdjd = v.iter().find(|x| x.code == "kdjd").expect("kdjd missing");
        assert_eq!(kdjd.reason, "邻键");
        assert!(kdjd.edit_bonus >= 3.0);

        // mugk -> mukg (adjacent transposition)
        let v2 = generate_code_variants("mugk", false);
        let mukg = v2.iter().find(|x| x.code == "mukg").expect("mukg missing");
        assert_eq!(mukg.reason, "换位");

        // ywcx -> ywcy (recognition code y)
        let v3 = generate_code_variants("ywcx", false);
        let ywcy = v3.iter().find(|x| x.code == "ywcy").expect("ywcy missing");
        assert_eq!(ywcy.reason, "识别码");
    }

    #[test]
    fn excludes_z_from_neighbors() {
        for k in b'a'..=b'y' {
            assert!(!lookup_neighbors(ROW_NEIGHBORS, k).contains(&b'z'));
            assert!(!lookup_neighbors(DIAG_NEIGHBORS, k).contains(&b'z'));
        }
    }

    #[test]
    fn real_data_neighbor_and_context_rescue() {
        let data_dir = {
            let portable = Path::new(r"D:\git\WindInput-Portable\WindInput-0.134.0\data");
            if portable
                .join("schemas/pinyin/grammar/wanxiang-lts-zh-hans.gram")
                .is_file()
            {
                portable
            } else {
                Path::new(r"C:\Program Files\WindInput\data")
            }
        };
        if !data_dir.is_dir() {
            return;
        }
        let mut cfg = wind_config::Config::default();
        cfg.schema.active = "wubi86_pinyin".to_string();
        let mgr = EngineManager::with_store_override(&cfg, Some(data_dir), None, None);
        let cs = mgr.charsets();
        let cc = wind_candidate::CommonChars::from_registry(&cs);
        let is_common = |text: &str| cc.is_string_common(text, &cs);

        let cases = [
            ("下午一起去喝咖", "kdjs", "啡", "kdjd"),
            ("我方有权提起诉", "ywcx", "讼", "ywcy"),
            ("违约方应当承担", "mugk", "赔", "mukg"),
            ("被告的行为构成", "wvpx", "侵", "wvpc"),
            ("", "kdjs", "啡", "kdjd"),
        ];
        for (ctx, bad, exp_char, exp_code) in cases {
            let t0 = std::time::Instant::now();
            let cands = rescue_empty_code(
                &mgr,
                "wubi86",
                bad,
                ctx,
                Some(data_dir),
                Some("wanxiang-lts-zh-hans.gram"),
                true,
                is_common,
                5,
            );
            let us = t0.elapsed().as_micros();
            let summary: Vec<String> = cands
                .iter()
                .map(|c| format!("{}({})", c.text, c.comment))
                .collect();
            eprintln!("[{us}us] ctx={ctx} bad={bad} -> {summary:?}");
            assert!(
                !cands.is_empty(),
                "expected rescue candidates for {bad}, got empty"
            );
            assert!(
                cands.iter().all(|c| is_common(&c.text)),
                "common_only=true must not return rare chars: {summary:?}"
            );
            assert_eq!(
                cands[0].text, exp_char,
                "expected top1={exp_char}({exp_code}) for {bad}, got {summary:?}"
            );
            assert!(cands[0].comment.contains(exp_code));
        }

        // Regression: under common_only=true, typing `anyt` must NOT rescue rare char `戉`
        let anyt = rescue_empty_code(
            &mgr,
            "wubi86",
            "anyt",
            "",
            Some(data_dir),
            Some("wanxiang-lts-zh-hans.gram"),
            true,
            is_common,
            5,
        );
        assert!(
            anyt.iter().all(|c| c.text != "戉" && is_common(&c.text)),
            "anyt must not surface rare char 戉 under common_only=true, got {:?}",
            anyt.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
    }

    #[test]
    fn e2e_anytls_never_surfaces_rare_char_under_general_mode() {
        use crate::coordinator::Coordinator;
        use wind_bridge::handler::{KeyAction, KeyEventData, MessageHandler};
        use wind_ipc::protocol::EVENT_KEY_DOWN;

        let data_dir = Path::new(r"C:\Program Files\WindInput\data");
        if !data_dir.is_dir() {
            return;
        }
        let mut cfg = wind_config::Config::default();
        cfg.schema.available = vec!["wubi86_pinyin".into()];
        cfg.schema.active = "wubi86_pinyin".into();
        cfg.input.default.chinese_mode = true;
        cfg.input.filter_mode = "general".into();
        cfg.input.rare_phrase = "filter".into();
        cfg.schema.codetable.single_char = true;
        cfg.schema.pinyin.single_char = false;

        let coord = Coordinator::new_headless(cfg, Some(data_dir));
        for ch in ['a', 'n', 'y', 't', 'l', 's'] {
            let vk = ch.to_ascii_uppercase() as u32;
            let ev = KeyEventData {
                key_code: vk,
                scan_code: 0,
                modifiers: 0,
                event_type: EVENT_KEY_DOWN,
                toggles: 0,
                event_seq: 0,
                prev_char: 0,
                seq_char: 0,
            };
            let act = coord.handle_key_event(&ev);
            let st = coord.state.lock().unwrap();
            let cands: Vec<String> = st
                .candidates
                .iter()
                .take(8)
                .map(|c| format!("{}({})", c.text, c.comment))
                .collect();
            eprintln!("key='{ch}' buf='{}' act={act:?} cands={cands:?}", st.input_buffer);
            assert!(
                st.candidates.iter().all(|c| c.text != "戉"),
                "rare char 戉 appeared in candidates at key '{ch}': {cands:?}"
            );
            if let KeyAction::InsertText { ref text, .. } = act {
                assert!(
                    !text.contains('戉'),
                    "rare char 戉 was committed at key '{ch}': {act:?}"
                );
            }
        }
    }

    #[test]
    fn e2e_mixed_pinyin_freq_enabled_while_wubi_fixed() {
        use crate::coordinator::Coordinator;
        use wind_bridge::handler::{KeyEventData, MessageHandler};
        use wind_ipc::protocol::EVENT_KEY_DOWN;
        use wind_store::Store;

        let data_dir = Path::new(r"C:\Program Files\WindInput\data");
        if !data_dir.is_dir() {
            return;
        }
        let db_path = std::env::temp_dir().join(format!(
            "wind_mixed_py_freq_{}.redb",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&db_path);
        let store = Arc::new(Store::open(&db_path).expect("open temp store"));

        let mut cfg = wind_config::Config::default();
        cfg.schema.available = vec!["wubi86_pinyin".into()];
        cfg.schema.active = "wubi86_pinyin".into();
        cfg.input.default.chinese_mode = true;
        cfg.schema.codetable.single_char = true;
        cfg.schema.codetable.frequency.enabled = false;
        cfg.schema.pinyin.single_char = false;
        cfg.schema.pinyin.frequency.enabled = true;

        let coord = Coordinator::new_headless_with_store(cfg, Some(data_dir), Arc::clone(&store));
        let send_vk = |vk: u32| {
            coord.handle_key_event(&KeyEventData {
                key_code: vk,
                scan_code: 0,
                modifiers: 0,
                event_type: EVENT_KEY_DOWN,
                toggles: 0,
                event_seq: 0,
                prev_char: 0,
                seq_char: 0,
            })
        };
        let type_str = |s: &str| {
            for ch in s.chars() {
                send_vk(ch.to_ascii_uppercase() as u32);
            }
        };

        // 1. 五笔选非首位字：不记频、不调序（100% 静态固定）
        type_str("ww");
        let (wb0, wb1) = {
            let st = coord.state.lock().unwrap();
            assert!(st.candidates.len() >= 2);
            (st.candidates[0].text.clone(), st.candidates[1].text.clone())
        };
        send_vk(b'2' as u32); // 选第 2 个五笔单字
        assert!(
            store.get_freq("wubi86", "ww", &wb1).unwrap().is_none(),
            "wubi86 frequency must stay disabled"
        );
        type_str("ww");
        {
            let st = coord.state.lock().unwrap();
            assert_eq!(st.candidates[0].text, wb0, "wubi86 top1 must stay fixed");
            assert_eq!(st.candidates[1].text, wb1, "wubi86 top2 must stay fixed");
        }
        send_vk(0x1B); // ESC 清空

        // 2. 拼音+五笔同码 `an`：多次选靠后的拼音词，拼音内部位次上升，但五笔首位「世」纹丝不动
        type_str("an");
        let (first_wb, target_py, orig_idx) = {
            let st = coord.state.lock().unwrap();
            let first = st.candidates[0].clone();
            assert_eq!(first.source, CandidateSource::CodeTable);
            let (idx, c) = st
                .candidates
                .iter()
                .enumerate()
                .filter(|(_, c)| c.source == CandidateSource::Pinyin)
                .nth(4)
                .expect("need >=5 pinyin candidates for `an`");
            (first.text.clone(), c.text.clone(), idx)
        };
        send_vk(0x1B);
        // 连续选 3 次该拼音候选
        for _ in 0..3 {
            type_str("an");
            let cur_idx = {
                let st = coord.state.lock().unwrap();
                st.candidates
                    .iter()
                    .position(|c| c.text == target_py && c.source == CandidateSource::Pinyin)
                    .expect("target_py missing")
            };
            assert!(cur_idx < 9);
            send_vk((b'1' as u32) + (cur_idx as u32));
        }
        let rec = store
            .get_freq("pinyin", "an", &target_py)
            .unwrap()
            .expect("pinyin freq must be recorded in `pinyin` bucket");
        assert!(rec.count >= 3);

        type_str("an");
        {
            let st = coord.state.lock().unwrap();
            assert_eq!(
                st.candidates[0].text, first_wb,
                "wubi86 top1 must never be overtaken by pinyin freq"
            );
            let new_idx = st
                .candidates
                .iter()
                .position(|c| c.text == target_py && c.source == CandidateSource::Pinyin)
                .expect("target_py missing after rerank");
            eprintln!("mixed `an`: wb_top={first_wb}, py `{target_py}` moved {orig_idx} -> {new_idx} (count={})", rec.count);
            assert!(
                new_idx < orig_idx,
                "pinyin candidate `{target_py}` should move up from {orig_idx}, got {new_idx}"
            );
        }
        let _ = std::fs::remove_file(&db_path);
    }
}
