use crate::asr::http_client_for_url;
use crate::llm::phonetic::is_phonetically_plausible_correction;
use crate::llm::{
    build_chat_completions_url, classify_llm_http_error, format_llm_reqwest_error, is_local_url,
    parse_chat_response,
};
use crate::models::{
    sanitize_error_message, AppConfig, CorrectionApplyMode, CorrectionRule, CorrectionRuleSource,
    CorrectionRuleStatus, EditLearningResult, LearnedCorrectionCandidate, LlmUsage,
    SuppressedCorrection, SuppressedVocabularyWord,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const LEARNING_REQUEST_TIMEOUT_FAST_MS: u64 = 15_000;
const LEARNING_REQUEST_TIMEOUT_REASONING_MS: u64 = 25_000;
const MAX_RULE_SPAN_CHARS: usize = 24;
const MAX_VOCAB_WORD_CHARS: usize = 24;
const MAX_PURE_CJK_VOCAB_CHARS: usize = 8;
const CONTEXT_WINDOW_CHARS: usize = 8;

const LEARNING_SYSTEM_PROMPT: &str = r#"你是语音输入后编辑纠错与专有新词提取器。你的任务是对比【原始上屏文本】与【用户手动修改后的文本】，先判断用户究竟在修哪个完整词，再精准提取真正有长期复用价值的「同音/近音语音识别误识别」规则与高价值专有新词。

【必须严格遵守】
1. 【局部修改整体词对齐】：用户经常只手动改了某个专有词里的 1–2 个字（如把「普罗米修思」里的「思」改成「斯」得到「普罗米修斯」，或把「图林测试」里的「林」改成「灵」得到「图灵测试」）。此时必须还原对应的**完整独立词条**（`普罗米修思→普罗米修斯`、`new_words: ["普罗米修斯"]`），绝不能只截出残缺的单字或半个词！
2. 仅提取读音明显接近的语音识别错词（同音字、平翘舌/前后鼻音/n-l 近音、中英谐音/拼写大小写纠正，如 贵斯→贵司、部属→部署、逃离→Tauri、ESR→ASR）。
3. 严禁提取：同义词替换（如 方案→计划、删除→去掉）、**在原本识别正确的词内部或前后补充/删减修饰字（如 渲染引擎→图形渲染引擎、表就做→回应表就做、调度策略→调度策略v2，这属于用户补充表达而非语音识别错误）**、两种都通顺的表达切换、整句改写、新增或删减完整想法、仅标点/语气词变动、单字常见虚词/代词（的/了/他/在/是/一等）、以及中文输入法未上屏的拼音中间态（如 ya元、pai'chi）。
4. `wrong` 和 `correct` 必须是精确的局部词组（通常 1–12 个字），绝不能把整句话或动宾/主谓短语放进去（如 给麦克风、回应表就做）。
5. 为每条规则准确标注 `"is_ambiguous"`（布尔值）：
   - `false`：仅当 `wrong` 明显是生造错词或语音乱码（如 贵斯、哈希充突、百瑞器、ESR、slope），在正常汉语/英语中几乎不会作为合法词出现；
   - `true`：当 `wrong` 本身是合法常用词，在不同语境下有真实原意（如 部属、不算、绘画、现实、攻击、逃离、死板）。
6. 【反过拟合上下文原则】：
   - 当 `is_ambiguous == false` 时，`context_before` 和 `context_after` **必须全部留空字符串 `""`**，让规则自然泛化；
   - 当 `is_ambiguous == true` 时，仅允许填写紧邻的领域搭配词（如 费用、单价、派驻、框架），**严禁填写**口语填充词、代词或衔接词（如 那这个、其实也一块、就按照你说的来吧、然后让、自己、不是叫、别用、了、啊、这个、那个）。
7. 【严格新词门禁】：
   - `new_words` **只能来自本次用户修改涉及的词**（即被你还原出的完整修正词），**严禁把句子里用户根本没修改过的其他词顺手放进 `new_words`**！
   - 每个 `new_words` 必须看起来是一个**真正独立、完整、有长期复用价值的专有名词**（产品名、项目名、游戏专名、技术专有术语、人名等）。
   - **严禁收录**：
     a) 看起来不像独立词的短语、临时组合拼接、或「往原本没识别错的词里/前后补充几个字」拼出来的扩写词（如 `渲染引擎→图形渲染引擎` 里的 `图形渲染引擎`、`tokio子代理` 只应提取未知专词 `tokio`、`git仓库`、`k8s集群`、`调度策略v2`、`给麦克风`、`回应表就做` 一律不要）；
     b) 普通高频日常词/泛技术词（如 统计、形式、待办、限时、养成、材质、模型、数据、文件、代码、功能、策略、引擎、代理、skill、context、model、code）；
     c) 文件路径、URL、下划线标识符（snake_case）、输入法拼音残片。
8. 宁缺毋滥：若本次编辑没有高质量的同音错词或专有新词，必须返回空数组：`{"corrections": [], "new_words": []}`。
9. 严禁输出任何解释或额外文字，只输出严格 JSON 对象：
{"corrections":[{"wrong":"","correct":"","context_before":"","context_after":"","is_ambiguous":false}],"new_words":[]}"#;

/// Deterministically applies ONLY effective `HardReplace` rules (`enabled && Active && HardReplace`)
/// to `text` with context checking, ASCII word-boundary protection, and idempotency guards.
/// Auto-learned `SoftHint` rules and staged `Candidate` rules NEVER run deterministic replacement.
pub fn apply_correction_rules(text: &str, rules: &[CorrectionRule]) -> String {
    if text.is_empty() || rules.is_empty() {
        return text.to_string();
    }

    let mut active: Vec<&CorrectionRule> = rules
        .iter()
        .filter(|r| {
            let w = r.wrong.trim();
            let c = r.correct.trim();
            r.is_hard_replace_effective() && !w.is_empty() && !c.is_empty() && w != c
        })
        .collect();

    if active.is_empty() {
        return text.to_string();
    }

    // Apply more specific (contextual), longer, higher-confirmation rules first.
    active.sort_by(|a, b| {
        let a_ctx = (!a.context_before.trim().is_empty() as u8)
            + (!a.context_after.trim().is_empty() as u8);
        let b_ctx = (!b.context_before.trim().is_empty() as u8)
            + (!b.context_after.trim().is_empty() as u8);
        b_ctx
            .cmp(&a_ctx)
            .then_with(|| b.wrong.trim().chars().count().cmp(&a.wrong.trim().chars().count()))
            .then_with(|| b.confirmations.cmp(&a.confirmations))
            .then_with(|| {
                let a_manual = matches!(a.source, CorrectionRuleSource::Manual);
                let b_manual = matches!(b.source, CorrectionRuleSource::Manual);
                b_manual.cmp(&a_manual)
            })
    });

    let mut current = text.to_string();
    for rule in active {
        current = apply_single_rule(&current, rule);
    }
    current
}

pub(super) fn apply_single_rule(text: &str, rule: &CorrectionRule) -> String {
    let wrong = rule.wrong.trim();
    let correct = rule.correct.trim();
    let ctx_before = rule.context_before.trim();
    let ctx_after = rule.context_after.trim();

    if wrong.is_empty() || correct.is_empty() || wrong == correct {
        return text.to_string();
    }

    let wrong_char_len = wrong.chars().count();
    let ascii_word_mode = is_pure_ascii_word(wrong);
    let mut out = String::with_capacity(text.len());
    let mut search_from = 0usize;
    let mut last_copied = 0usize;

    while search_from < text.len() {
        let next_match = if ascii_word_mode {
            find_ascii_case_insensitive(text, wrong, search_from)
        } else {
            text[search_from..]
                .find(wrong)
                .map(|rel| (search_from + rel, search_from + rel + wrong.len()))
        };

        let Some((start, end)) = next_match else {
            break;
        };

        let should_replace = match_satisfies_guards(
            text,
            start,
            end,
            wrong,
            wrong_char_len,
            correct,
            ctx_before,
            ctx_after,
            ascii_word_mode,
        );

        if should_replace {
            out.push_str(&text[last_copied..start]);
            out.push_str(correct);
            last_copied = end;
            search_from = end;
        } else {
            // Advance safely by one UTF-8 character past `start`.
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + step;
        }
    }

    if last_copied == 0 {
        return text.to_string();
    }
    out.push_str(&text[last_copied..]);
    out
}

#[allow(clippy::too_many_arguments)]
fn match_satisfies_guards(
    text: &str,
    start: usize,
    end: usize,
    wrong: &str,
    wrong_char_len: usize,
    correct: &str,
    ctx_before: &str,
    ctx_after: &str,
    ascii_word_mode: bool,
) -> bool {
    // 1. Word-boundary guard for pure ASCII words (e.g., avoid matching "git" inside "digital").
    if ascii_word_mode && !has_ascii_word_boundaries(text, start, end) {
        return false;
    }

    // 2. Context guard when context_before / context_after are specified.
    // Trim whitespace on the immediate boundary so CJK-Latin spacing ("去 slope", "题 一") matches cleanly.
    // For single-char `wrong` or short contexts (<= 2 chars), require strict immediate adjacency
    // (`ends_with` / `starts_with`) so a 1-char context like "一" can never match 5+ chars away.
    if !ctx_before.is_empty() {
        let before_trimmed = text[..start].trim_end();
        if !matches_context_before(before_trimmed, ctx_before, wrong_char_len) {
            return false;
        }
    }
    if !ctx_after.is_empty() {
        let after_trimmed = text[end..].trim_start();
        if !matches_context_after(after_trimmed, ctx_after, wrong_char_len) {
            return false;
        }
    }

    // 3. Idempotency guard: if `wrong` is contained inside `correct` (e.g. "Claude" -> "Claude Code"),
    // do not re-expand an occurrence that is already part of `correct`.
    !is_already_part_of_correct(text, start, end, wrong, correct)
}

fn rule_matches_in_text(text: &str, rule: &CorrectionRule) -> bool {
    let wrong = rule.wrong.trim();
    let correct = rule.correct.trim();
    let ctx_before = rule.context_before.trim();
    let ctx_after = rule.context_after.trim();
    if wrong.is_empty() || correct.is_empty() || wrong == correct {
        return false;
    }

    let wrong_char_len = wrong.chars().count();
    let ascii_word_mode = is_pure_ascii_word(wrong);
    let mut search_from = 0usize;

    while search_from < text.len() {
        let next_match = if ascii_word_mode {
            find_ascii_case_insensitive(text, wrong, search_from)
        } else {
            text[search_from..]
                .find(wrong)
                .map(|rel| (search_from + rel, search_from + rel + wrong.len()))
        };
        let Some((start, end)) = next_match else {
            break;
        };
        if match_satisfies_guards(
            text,
            start,
            end,
            wrong,
            wrong_char_len,
            correct,
            ctx_before,
            ctx_after,
            ascii_word_mode,
        ) {
            return true;
        }
        let step = text[start..].chars().next().map_or(1, char::len_utf8);
        search_from = start + step;
    }
    false
}

/// Counts non-overlapping occurrences of a rule term (`wrong` or `correct`) in `text`,
/// applying ASCII word-boundary checks for pure ASCII alphabetic terms and exact substring
/// matching for CJK/mixed terms.
pub fn count_rule_term_occurrences(text: &str, term: &str) -> usize {
    let needle = term.trim();
    if text.is_empty() || needle.is_empty() {
        return 0;
    }
    if is_pure_ascii_word(needle) {
        let mut count = 0usize;
        let mut from = 0usize;
        while let Some((start, end)) = find_ascii_case_insensitive(text, needle, from) {
            if has_ascii_word_boundaries(text, start, end) {
                count += 1;
                from = end;
            } else {
                let step = text[start..].chars().next().map_or(1, char::len_utf8);
                from = start + step;
            }
        }
        count
    } else {
        text.matches(needle).count()
    }
}

/// Detects which enabled `CorrectionRule`s actually fired between `raw_text` (ASR output)
/// and `final_text` (text about to be injected), catching BOTH deterministic replacements
/// and LLM-guided replacements.
pub fn detect_triggered_correction_rules(
    raw_text: &str,
    final_text: &str,
    rules: &[CorrectionRule],
) -> Vec<CorrectionRule> {
    if raw_text.is_empty() || final_text.is_empty() || rules.is_empty() {
        return Vec::new();
    }
    let mut seen_ids = HashSet::new();
    let mut triggered = Vec::new();
    for rule in rules {
        let wrong = rule.wrong.trim();
        let correct = rule.correct.trim();
        if !rule.is_effective() || wrong.is_empty() || correct.is_empty() || wrong == correct {
            continue;
        }
        let raw_wrong = count_rule_term_occurrences(raw_text, wrong);
        let final_wrong = count_rule_term_occurrences(final_text, wrong);
        let raw_correct = count_rule_term_occurrences(raw_text, correct);
        let final_correct = count_rule_term_occurrences(final_text, correct);
        if raw_wrong > final_wrong
            && final_correct > raw_correct
            && seen_ids.insert(rule.id.clone())
        {
            triggered.push(rule.clone());
        }
    }
    triggered
}

/// Detects which previously triggered rules the user manually reverted back (`correct -> wrong`)
/// when editing `original_pasted` into `edited_text`.
pub fn detect_reverted_correction_rules(
    original_pasted: &str,
    edited_text: &str,
    triggered_rules: &[CorrectionRule],
) -> Vec<CorrectionRule> {
    if original_pasted.is_empty() || edited_text.is_empty() || triggered_rules.is_empty() {
        return Vec::new();
    }
    let mut seen_ids = HashSet::new();
    let mut reverted = Vec::new();
    for rule in triggered_rules {
        let wrong = rule.wrong.trim();
        let correct = rule.correct.trim();
        if wrong.is_empty() || correct.is_empty() || wrong == correct {
            continue;
        }
        let orig_correct = count_rule_term_occurrences(original_pasted, correct);
        let edited_correct = count_rule_term_occurrences(edited_text, correct);
        let orig_wrong = count_rule_term_occurrences(original_pasted, wrong);
        let edited_wrong = count_rule_term_occurrences(edited_text, wrong);
        if edited_correct < orig_correct
            && edited_wrong > orig_wrong
            && seen_ids.insert(rule.id.clone())
        {
            reverted.push(rule.clone());
        }
    }
    reverted
}

/// Returns `true` when every substantive edit between `original_pasted` and `edited_text` is
/// completely explained by reverting `reverted_rules` (`r.correct -> r.wrong`, modulo optional
/// boundary whitespace/punctuation), allowing the daemon to skip `learn_from_edit` at zero LLM cost.
pub fn is_pure_rule_reversion(
    original_pasted: &str,
    edited_text: &str,
    reverted_rules: &[CorrectionRule],
) -> bool {
    if reverted_rules.is_empty() {
        return false;
    }
    let pairs: Vec<(&str, &str)> = reverted_rules
        .iter()
        .map(|r| (r.correct.trim(), r.wrong.trim()))
        .filter(|(c, w)| !c.is_empty() && !w.is_empty())
        .collect();
    if pairs.is_empty() {
        return false;
    }

    let orig = original_pasted.trim();
    let edit = edited_text.trim();
    let mut i = 0usize;
    let mut j = 0usize;
    let mut matched_reversion = false;

    while i < orig.len() || j < edit.len() {
        // 1. Advance identical characters directly.
        if i < orig.len() && j < edit.len() {
            if let (Some(co), Some(ce)) = (orig[i..].chars().next(), edit[j..].chars().next()) {
                if co == ce {
                    i += co.len_utf8();
                    j += ce.len_utf8();
                    continue;
                }
            }
        }

        // 2. Check if the divergence starts with a reverted pair (`r.correct` in orig -> `r.wrong` in edit).
        let mut advanced_pair = false;
        for &(correct, wrong) in &pairs {
            if orig[i..].len() >= correct.len()
                && edit[j..].len() >= wrong.len()
                && starts_with_rule_term(&orig[i..], correct)
                && starts_with_rule_term(&edit[j..], wrong)
            {
                i += correct.len();
                j += wrong.len();
                matched_reversion = true;
                advanced_pair = true;
                break;
            }
        }
        if advanced_pair {
            continue;
        }

        // 3. Skip incidental whitespace or punctuation differences around an edit boundary.
        if i < orig.len() {
            if let Some(co) = orig[i..].chars().next() {
                if co.is_whitespace() || is_common_punct(co) {
                    i += co.len_utf8();
                    continue;
                }
            }
        }
        if j < edit.len() {
            if let Some(ce) = edit[j..].chars().next() {
                if ce.is_whitespace() || is_common_punct(ce) {
                    j += ce.len_utf8();
                    continue;
                }
            }
        }

        // Unexplained substantive edit remains (user also fixed something else).
        return false;
    }

    matched_reversion
}

fn starts_with_rule_term(slice: &str, term: &str) -> bool {
    if slice.len() < term.len() || !slice.is_char_boundary(term.len()) {
        return false;
    }
    if is_pure_ascii_word(term) {
        slice.as_bytes()[..term.len()].eq_ignore_ascii_case(term.as_bytes())
    } else {
        slice.starts_with(term)
    }
}

/// Strips any ping-pong reverse candidates (`r.correct -> r.wrong`) and reverted `r.wrong`
/// hotwords from an `EditLearningResult` when other edits were learned alongside a rule reversion.
pub fn filter_reverted_learning_result(
    result: &mut EditLearningResult,
    reverted_rules: &[CorrectionRule],
) {
    if reverted_rules.is_empty() {
        return;
    }
    let blocked_reverse: HashSet<(String, String)> = reverted_rules
        .iter()
        .map(|r| {
            (
                r.correct.trim().to_ascii_lowercase(),
                r.wrong.trim().to_ascii_lowercase(),
            )
        })
        .collect();
    let blocked_words: HashSet<String> = reverted_rules
        .iter()
        .map(|r| r.wrong.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();

    result.rules.retain(|cand| {
        let key = (
            cand.wrong.trim().to_ascii_lowercase(),
            cand.correct.trim().to_ascii_lowercase(),
        );
        !blocked_reverse.contains(&key)
    });
    result
        .new_words
        .retain(|w| !blocked_words.contains(&w.trim().to_ascii_lowercase()));
}

fn is_pure_ascii_word(s: &str) -> bool {
    !s.is_empty()
        && s.is_ascii()
        && s.bytes()
            .any(|b| b.is_ascii_alphabetic())
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str, from: usize) -> Option<(usize, usize)> {
    let h_bytes = haystack.as_bytes();
    let n_bytes = needle.as_bytes();
    if n_bytes.is_empty() || from + n_bytes.len() > h_bytes.len() {
        return None;
    }
    let mut i = from;
    while i + n_bytes.len() <= h_bytes.len() {
        if haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + n_bytes.len())
            && h_bytes[i..i + n_bytes.len()].eq_ignore_ascii_case(n_bytes)
        {
            return Some((i, i + n_bytes.len()));
        }
        i += 1;
    }
    None
}

fn has_ascii_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let prev_is_ident = text[..start]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let next_is_ident = text[end..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    !prev_is_ident && !next_is_ident
}

fn trailing_chars(s: &str, max_chars: usize) -> &str {
    let mut iter = s.char_indices().rev();
    let mut start_idx = s.len();
    for _ in 0..max_chars {
        if let Some((idx, _)) = iter.next() {
            start_idx = idx;
        } else {
            return s;
        }
    }
    &s[start_idx..]
}

fn leading_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn matches_context_before(before_trimmed: &str, ctx_before: &str, wrong_char_len: usize) -> bool {
    let ctx_trimmed = ctx_before.trim();
    if ctx_trimmed.is_empty() {
        return true;
    }
    let ctx_len = ctx_trimmed.chars().count();
    if wrong_char_len == 1 || ctx_len <= 2 {
        return ends_with_context(before_trimmed, ctx_trimmed);
    }
    let window = trailing_chars(before_trimmed, CONTEXT_WINDOW_CHARS.max(ctx_len + 2));
    contains_context(window, ctx_trimmed)
}

fn matches_context_after(after_trimmed: &str, ctx_after: &str, wrong_char_len: usize) -> bool {
    let ctx_trimmed = ctx_after.trim();
    if ctx_trimmed.is_empty() {
        return true;
    }
    let ctx_len = ctx_trimmed.chars().count();
    if wrong_char_len == 1 || ctx_len <= 2 {
        return starts_with_context(after_trimmed, ctx_trimmed);
    }
    let window = leading_chars(after_trimmed, CONTEXT_WINDOW_CHARS.max(ctx_len + 2));
    contains_context(window, ctx_trimmed)
}

fn ends_with_context(before_trimmed: &str, ctx: &str) -> bool {
    let direct = if ctx.is_ascii() {
        before_trimmed
            .to_ascii_lowercase()
            .ends_with(&ctx.to_ascii_lowercase())
    } else {
        before_trimmed.ends_with(ctx)
    };
    if direct {
        return true;
    }
    // Tolerate internal CJK/Latin spacing inside a short suffix (e.g. "用 Tauri" vs "用Tauri").
    let ctx_compact: String = ctx
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if ctx_compact.is_empty() {
        return false;
    }
    let tail = trailing_chars(before_trimmed, ctx.chars().count() + 4);
    let tail_compact: String = tail
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    tail_compact.ends_with(&ctx_compact)
}

fn starts_with_context(after_trimmed: &str, ctx: &str) -> bool {
    let direct = if ctx.is_ascii() {
        after_trimmed
            .to_ascii_lowercase()
            .starts_with(&ctx.to_ascii_lowercase())
    } else {
        after_trimmed.starts_with(ctx)
    };
    if direct {
        return true;
    }
    let ctx_compact: String = ctx
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if ctx_compact.is_empty() {
        return false;
    }
    let head = leading_chars(after_trimmed, ctx.chars().count() + 4);
    let head_compact: String = head
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    head_compact.starts_with(&ctx_compact)
}

fn contains_context(window: &str, ctx: &str) -> bool {
    let ctx_trimmed = ctx.trim();
    if ctx_trimmed.is_empty() {
        return true;
    }
    let direct = if ctx_trimmed.is_ascii() {
        window
            .to_ascii_lowercase()
            .contains(&ctx_trimmed.to_ascii_lowercase())
    } else {
        window.contains(ctx_trimmed)
    };
    if direct {
        return true;
    }
    // Tolerate CJK/Latin boundary spacing differences (e.g. "用 Tauri" vs "用Tauri").
    let win_compact: String = window
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let ctx_compact: String = ctx_trimmed
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    !ctx_compact.is_empty() && win_compact.contains(&ctx_compact)
}

fn is_already_part_of_correct(
    text: &str,
    start: usize,
    end: usize,
    wrong: &str,
    correct: &str,
) -> bool {
    let wrong_lower = wrong.to_ascii_lowercase();
    let correct_lower = correct.to_ascii_lowercase();
    if !correct_lower.contains(&wrong_lower) {
        return false;
    }

    // Check every position where `wrong` appears inside `correct` to see if `text` already holds `correct`.
    let mut offset = 0usize;
    while let Some(rel) = correct_lower[offset..].find(&wrong_lower) {
        let pos_in_correct = offset + rel;
        if let Some(cand_start) = start.checked_sub(pos_in_correct) {
            let cand_end = cand_start + correct.len();
            if cand_end <= text.len()
                && text.is_char_boundary(cand_start)
                && text.is_char_boundary(cand_end)
                && cand_start <= start
                && cand_end >= end
            {
                let slice = &text[cand_start..cand_end];
                if slice == correct
                    || (correct.len() > wrong.len() && slice.eq_ignore_ascii_case(correct))
                {
                    return true;
                }
            }
        }
        let step = correct_lower[pos_in_correct..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        offset = pos_in_correct + step;
    }
    false
}

/// Selects up to `max_rules` effective (`enabled && Active`) rules — covering BOTH `SoftHint`
/// and `HardReplace` while excluding `Candidate` rules — for runtime LLM reference, prioritizing
/// rules that match `raw_text` and gating single-char rules strictly on live adjacent context match.
pub fn select_rules_for_prompt<'a>(
    raw_text: &str,
    rules: &'a [CorrectionRule],
    max_rules: usize,
) -> Vec<&'a CorrectionRule> {
    if max_rules == 0 || rules.is_empty() {
        return Vec::new();
    }

    let mut candidates: Vec<(&'a CorrectionRule, bool)> = rules
        .iter()
        .filter(|r| {
            let w = r.wrong.trim();
            let c = r.correct.trim();
            r.is_effective() && !w.is_empty() && !c.is_empty() && w != c
        })
        .filter_map(|r| {
            let w = r.wrong.trim();
            let exact_matched = rule_matches_in_text(raw_text, r);
            // Never inject single-character rules into the LLM prompt unless their exact adjacent
            // context actually matched in `raw_text` (prevents e.g. `题 -> Tier` poisoning `标题`).
            if w.chars().count() == 1 && !exact_matched {
                return None;
            }
            Some((r, exact_matched))
        })
        .collect();

    candidates.sort_by(|(a, a_match), (b, b_match)| {
        b_match
            .cmp(a_match)
            .then_with(|| b.confirmations.cmp(&a.confirmations))
            .then_with(|| {
                let a_manual = matches!(a.source, CorrectionRuleSource::Manual);
                let b_manual = matches!(b.source, CorrectionRuleSource::Manual);
                b_manual.cmp(&a_manual)
            })
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    candidates
        .into_iter()
        .take(max_rules)
        .map(|(r, _)| r)
        .collect()
}

/// Formats selected effective `CorrectionRule`s as a clean, transparent runtime semantic reference
/// block supplied alongside `prompt.txt` during Sub-pipeline A without ever modifying `prompt.txt`.
pub fn format_correction_rules_reference(
    raw_text: &str,
    rules: &[CorrectionRule],
    max_rules: usize,
) -> Option<String> {
    let selected = select_rules_for_prompt(raw_text, rules, max_rules);
    if selected.is_empty() {
        return None;
    }

    let mut out = String::from(
        "【个人语义纠错参考（仅当错词读音接近且放回原句明显说不通时才纠正；如果原词放回原句本身完全通顺、两种表达都合理，严禁强行改写；严禁改变说话人语气或情绪）】\n",
    );
    for rule in selected {
        let wrong = rule.wrong.trim();
        let correct = rule.correct.trim();
        let before = rule.context_before.trim();
        let after = rule.context_after.trim();
        let tag = match rule.apply_mode {
            CorrectionApplyMode::HardReplace => "[必改] ",
            CorrectionApplyMode::SoftHint => "",
        };
        match (before.is_empty(), after.is_empty()) {
            (true, true) => {
                out.push_str(&format!("- {tag}「{wrong}」→「{correct}」\n"));
            }
            (false, true) => {
                out.push_str(&format!("- {tag}「{wrong}」→「{correct}」（前文：{before}）\n"));
            }
            (true, false) => {
                out.push_str(&format!("- {tag}「{wrong}」→「{correct}」（后文：{after}）\n"));
            }
            (false, false) => {
                out.push_str(&format!(
                    "- {tag}「{wrong}」→「{correct}」（前文：{before}，后文：{after}）\n"
                ));
            }
        }
    }
    Some(out)
}

/// Checks locally whether `(original_pasted, edited_text)` looks like a plausible post-paste edit
/// worth sending to the independent learning LLM (avoids spending tokens on identical text or
/// completely unrelated rewrites/pastes).
pub fn is_plausible_edit_for_learning(original_pasted: &str, edited_text: &str) -> bool {
    let orig = original_pasted.trim();
    let edited = edited_text.trim();
    if orig.is_empty() || edited.is_empty() || orig == edited {
        return false;
    }

    // Pure punctuation / whitespace-only edits are not ASR vocabulary corrections.
    if strip_whitespace_and_punct(orig) == strip_whitespace_and_punct(edited) {
        return false;
    }

    // Reject unfinished Chinese IME pinyin composition states (e.g. "ya元", "pai'chi").
    if looks_like_ime_composition_fragment(orig, edited) {
        return false;
    }

    let orig_len = orig.chars().count();
    let edited_len = edited.chars().count();
    if orig_len > 2_000 || edited_len > 2_000 {
        return false;
    }

    // Reject drastic length explosions or deletions (>3x+40 chars or <30% of original when orig >= 10 chars).
    if edited_len > orig_len.saturating_mul(3).saturating_add(40) {
        return false;
    }
    if orig_len >= 10 && edited_len * 10 < orig_len * 3 {
        return false;
    }

    // Require meaningful character overlap when strings are non-trivial, so pasting an unrelated
    // paragraph over the dictation does not trigger an LLM call.
    if orig_len >= 8 && edited_len >= 8 {
        let overlap = char_multiset_dice_similarity(orig, edited);
        if overlap < 0.30 {
            return false;
        }
    }

    true
}

fn strip_whitespace_and_punct(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !is_common_punct(*c))
        .collect()
}

fn is_common_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。'
                | '！'
                | '？'
                | '、'
                | '；'
                | '：'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '—'
                | '…'
                | '·'
        )
}

fn char_multiset_dice_similarity(a: &str, b: &str) -> f64 {
    use std::collections::HashMap;
    let mut counts_a: HashMap<char, usize> = HashMap::new();
    let mut len_a = 0usize;
    for ch in a.chars().flat_map(char::to_lowercase) {
        if !ch.is_whitespace() {
            *counts_a.entry(ch).or_insert(0) += 1;
            len_a += 1;
        }
    }
    let mut shared = 0usize;
    let mut len_b = 0usize;
    for ch in b.chars().flat_map(char::to_lowercase) {
        if !ch.is_whitespace() {
            len_b += 1;
            if let Some(cnt) = counts_a.get_mut(&ch) {
                if *cnt > 0 {
                    *cnt -= 1;
                    shared += 1;
                }
            }
        }
    }
    if len_a + len_b == 0 {
        return 0.0;
    }
    (2.0 * shared as f64) / ((len_a + len_b) as f64)
}

/// Detects unfinished Chinese IME pinyin composition snapshots such as `pai'chi` or `ya元`,
/// preventing half-typed pinyin from triggering LLM learning calls or polluting rules/vocab.
pub fn looks_like_ime_composition_fragment(original: &str, edited: &str) -> bool {
    let orig_chars: Vec<(usize, char)> = original.char_indices().collect();
    let edit_chars: Vec<(usize, char)> = edited.char_indices().collect();

    let mut prefix = 0usize;
    while prefix < orig_chars.len()
        && prefix < edit_chars.len()
        && orig_chars[prefix].1 == edit_chars[prefix].1
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < orig_chars.len()
        && suffix + prefix < edit_chars.len()
        && orig_chars[orig_chars.len() - 1 - suffix].1
            == edit_chars[edit_chars.len() - 1 - suffix].1
    {
        suffix += 1;
    }

    let orig_start = orig_chars
        .get(prefix)
        .map_or(original.len(), |(idx, _)| *idx);
    let orig_end = if suffix == 0 {
        original.len()
    } else {
        orig_chars[orig_chars.len() - suffix].0
    };
    let edit_start = edit_chars
        .get(prefix)
        .map_or(edited.len(), |(idx, _)| *idx);
    let edit_end = if suffix == 0 {
        edited.len()
    } else {
        edit_chars[edit_chars.len() - suffix].0
    };

    if edit_start >= edit_end {
        return false;
    }

    let orig_diff = &original[orig_start..orig_end];
    let edit_diff = &edited[edit_start..edit_end];

    // 1. Pinyin syllable apostrophe (e.g. `pai'chi`, `xi'an`, `zhe'ge`), excluding standard English contractions.
    if contains_pinyin_apostrophe(edit_diff) {
        return true;
    }

    // 2. Short all-lowercase ASCII fragment directly glued to an adjacent CJK char where the user
    // replaced CJK characters inside a word without committing the IME candidate (e.g. `雅元` -> `ya元`).
    let edit_trimmed = edit_diff.trim();
    if orig_diff.chars().any(is_cjk_char)
        && !edit_trimmed.is_empty()
        && edit_trimmed.len() <= 10
        && edit_trimmed.bytes().all(|b| b.is_ascii_lowercase())
    {
        let prev_is_cjk = edited[..edit_start]
            .chars()
            .next_back()
            .is_some_and(is_cjk_char);
        let next_is_cjk = edited[edit_end..]
            .chars()
            .next()
            .is_some_and(is_cjk_char);
        if (prev_is_cjk || next_is_cjk) && looks_like_pinyin_syllable_prefix(edit_trimmed) {
            return true;
        }
    }

    false
}

fn contains_pinyin_apostrophe(s: &str) -> bool {
    const ENGLISH_CONTRACTIONS: &[&str] = &[
        "don't", "doesn't", "didn't", "won't", "can't", "couldn't", "shouldn't", "wouldn't",
        "isn't", "aren't", "wasn't", "weren't", "haven't", "hasn't", "hadn't", "it's", "that's",
        "what's", "there's", "here's", "he's", "she's", "let's", "i'm", "i've", "i'll", "i'd",
        "we're", "we've", "we'll", "you're", "you've", "you'll", "they're", "they've", "they'll",
    ];
    for token in s.split(|c: char| !(c.is_ascii_alphabetic() || c == '\'')) {
        let lower = token.to_ascii_lowercase();
        if lower.len() < 3 || !lower.contains('\'') {
            continue;
        }
        if ENGLISH_CONTRACTIONS.contains(&lower.as_str()) {
            continue;
        }
        let bytes = lower.as_bytes();
        for i in 1..bytes.len() - 1 {
            if bytes[i] == b'\'' && bytes[i - 1].is_ascii_alphabetic() && bytes[i + 1].is_ascii_alphabetic() {
                return true;
            }
        }
    }
    false
}

fn looks_like_pinyin_syllable_prefix(s: &str) -> bool {
    if s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    // Single-letter or short lowercase letter chunks glued to CJK during typing (excluding known short acronyms like "ui"/"ai"/"io"/"db"/"os"/"go"/"js"/"ts"/"py"/"rs").
    const KNOWN_SHORT_TECH: &[&str] = &[
        "ai", "ui", "ux", "io", "db", "os", "go", "js", "ts", "py", "rs", "pr", "ci", "cd",
        "vm", "ip", "id", "qa", "ok", "vs", "v2", "v3",
    ];
    if KNOWN_SHORT_TECH.contains(&s) {
        return false;
    }
    // Pinyin never contains `v` except after l/n, and almost always has a vowel (a/e/i/o/u) or is 1-2 consonant initials.
    let has_vowel = s
        .bytes()
        .any(|b| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u'));
    s.len() <= 2 || has_vowel
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditChangeSpan {
    pub start: usize,
    pub end: usize,
    /// `true` when characters were purely inserted at this site without replacing/deleting any
    /// original character (e.g. inserting `图形` inside `渲染引擎` -> `图形渲染引擎`).
    pub is_pure_insertion: bool,
}

/// Computes byte spans in `edited` corresponding to characters added, replaced,
/// or deletion points (`start == end`) relative to `original`, tagging whether each span
/// is a pure insertion vs. a substitution/deletion.
/// - Substitution/deletion spans allow whole-word expansion around the changed chars (e.g. `普罗米修思` -> `普罗米修斯`).
/// - Pure insertion spans forbid gluing untouched surrounding chars into an expanded compound word (e.g. `渲染引擎` -> `图形渲染引擎`).
pub fn compute_edited_change_spans(original: &str, edited: &str) -> Vec<EditChangeSpan> {
    let orig_chars: Vec<(usize, char)> = original.char_indices().collect();
    let edit_chars: Vec<(usize, char)> = edited.char_indices().collect();

    let mut prefix = 0usize;
    while prefix < orig_chars.len()
        && prefix < edit_chars.len()
        && orig_chars[prefix].1 == edit_chars[prefix].1
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix + prefix < orig_chars.len()
        && suffix + prefix < edit_chars.len()
        && orig_chars[orig_chars.len() - 1 - suffix].1
            == edit_chars[edit_chars.len() - 1 - suffix].1
    {
        suffix += 1;
    }

    let a_len = orig_chars.len() - prefix - suffix;
    let b_len = edit_chars.len() - prefix - suffix;

    if a_len == 0 && b_len == 0 {
        return Vec::new();
    }

    let byte_at = |char_idx: usize| -> usize {
        edit_chars.get(char_idx).map_or(edited.len(), |(b, _)| *b)
    };

    // Pure deletion in `edited`: zero-width non-insertion anchor at the deletion site.
    if b_len == 0 {
        let pos = byte_at(prefix);
        return vec![EditChangeSpan {
            start: pos,
            end: pos,
            is_pure_insertion: false,
        }];
    }

    // Pure insertion in `edited` (zero chars removed from `original`).
    if a_len == 0 {
        return vec![EditChangeSpan {
            start: byte_at(prefix),
            end: byte_at(prefix + b_len),
            is_pure_insertion: true,
        }];
    }

    // Very large diff fallback -> single substitution span.
    if a_len.saturating_mul(b_len) > 200_000 {
        return vec![EditChangeSpan {
            start: byte_at(prefix),
            end: byte_at(prefix + b_len),
            is_pure_insertion: false,
        }];
    }

    // Character-level LCS over the trimmed middle slices to isolate disjoint edit sites
    // and classify each hunk as pure insertion vs. substitution/deletion.
    let cols = b_len + 1;
    let mut dp = vec![0u32; (a_len + 1) * cols];
    for i in (0..a_len).rev() {
        let ca = orig_chars[prefix + i].1;
        for j in (0..b_len).rev() {
            let cb = edit_chars[prefix + j].1;
            dp[i * cols + j] = if ca == cb {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    let mut spans: Vec<EditChangeSpan> = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    let mut cur_start: Option<usize> = None;
    let mut cur_had_orig_removed = false;

    while i < a_len || j < b_len {
        if i < a_len && j < b_len && orig_chars[prefix + i].1 == edit_chars[prefix + j].1 {
            if let Some(s) = cur_start.take() {
                spans.push(EditChangeSpan {
                    start: s,
                    end: byte_at(prefix + j),
                    is_pure_insertion: !cur_had_orig_removed,
                });
                cur_had_orig_removed = false;
            }
            i += 1;
            j += 1;
        } else if j < b_len
            && (i == a_len || dp[i * cols + (j + 1)] >= dp[(i + 1) * cols + j])
        {
            if cur_start.is_none() {
                cur_start = Some(byte_at(prefix + j));
                cur_had_orig_removed = false;
            }
            j += 1;
        } else {
            // Character deleted/replaced from `original` at position `prefix + j`.
            if cur_start.is_none() {
                cur_start = Some(byte_at(prefix + j));
            }
            cur_had_orig_removed = true;
            i += 1;
        }
    }
    if let Some(s) = cur_start.take() {
        spans.push(EditChangeSpan {
            start: s,
            end: byte_at(prefix + b_len),
            is_pure_insertion: !cur_had_orig_removed,
        });
    }

    spans
}

fn word_overlaps_edit_spans(
    edited: &str,
    word: &str,
    change_spans: &[EditChangeSpan],
) -> bool {
    if word.is_empty() || change_spans.is_empty() {
        return false;
    }
    let ascii_mode = word.is_ascii();
    let mut from = 0usize;
    while from < edited.len() {
        let next = if ascii_mode {
            find_ascii_case_insensitive(edited, word, from)
        } else {
            edited[from..]
                .find(word)
                .map(|rel| (from + rel, from + rel + word.len()))
        };
        let Some((w_start, w_end)) = next else {
            break;
        };
        for span in change_spans {
            if span.start == span.end {
                // Zero-width deletion point strictly inside the resulting word.
                if !span.is_pure_insertion && w_start < span.start && span.start < w_end {
                    return true;
                }
            } else if w_start < span.end && span.start < w_end {
                if !span.is_pure_insertion {
                    // Substitution edit: allow whole-word expansion (e.g. `普罗米修[思->斯]` -> `普罗米修斯`).
                    return true;
                }
                // Pure insertion edit: ONLY accept if the candidate word lies entirely inside
                // the newly inserted span (reject gluing untouched base chars like `[图形]渲染引擎`).
                if w_start >= span.start && w_end <= span.end {
                    return true;
                }
            }
        }
        let step = edited[w_start..].chars().next().map_or(1, char::len_utf8);
        from = w_start + step;
    }
    false
}

/// Sub-pipeline B: Independent async post-edit learning LLM call with multi-layer deterministic guards.
///
/// Compares `original_pasted` against `edited_text` using `config.resolve_correction_llm_endpoint()`
/// (`temperature = 0.1`, configurable `reasoning_effort` defaulting to `"low"`), extracts genuine
/// phonetically plausible whole-word ASR corrections (`is_ambiguous` classified) and diff-anchored
/// high-value new vocabulary candidates, filters against suppression blacklists, wordhood/IME guards,
/// vocabulary/history dual-use, phonetic gate, and filler contexts, and returns full token usage.
#[allow(clippy::too_many_arguments)]
pub async fn learn_from_edit(
    original_pasted: &str,
    edited_text: &str,
    existing_vocab: &[String],
    existing_rules: &[CorrectionRule],
    suppressed: &[SuppressedCorrection],
    suppressed_vocab: &[SuppressedVocabularyWord],
    recent_history_texts: &[String],
    config: &AppConfig,
    cancel: CancellationToken,
) -> Result<EditLearningResult, String> {
    let (provider, base_url, api_key, model) = config.resolve_correction_llm_endpoint();

    if !is_plausible_edit_for_learning(original_pasted, edited_text) {
        return Ok(EditLearningResult {
            rules: Vec::new(),
            new_words: Vec::new(),
            latency_ms: 0,
            usage: None,
            provider,
            model,
        });
    }

    if cancel.is_cancelled() {
        return Err("已取消".to_string());
    }

    let endpoint = build_chat_completions_url(&base_url);
    if api_key.trim().is_empty() && !is_local_url(&endpoint) {
        return Err("未配置自动学习 LLM API Key".to_string());
    }

    let user_msg = build_learning_user_message(
        original_pasted.trim(),
        edited_text.trim(),
        existing_vocab,
        existing_rules,
    );

    let reasoning_effort = config
        .correction
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("low");

    let start = Instant::now();
    let (raw_json, usage) = call_learning_llm(
        &endpoint,
        &api_key,
        model.trim(),
        &base_url,
        &user_msg,
        reasoning_effort,
        &cancel,
    )
    .await?;

    let (rules, new_words) = parse_and_filter_learning_json(
        &raw_json,
        original_pasted,
        edited_text,
        existing_vocab,
        existing_rules,
        suppressed,
        suppressed_vocab,
        recent_history_texts,
    )?;

    Ok(EditLearningResult {
        rules,
        new_words,
        latency_ms: start.elapsed().as_millis() as u64,
        usage: Some(usage),
        provider,
        model,
    })
}

fn build_learning_user_message(
    original_pasted: &str,
    edited_text: &str,
    existing_vocab: &[String],
    existing_rules: &[CorrectionRule],
) -> String {
    let mut msg = format!(
        "【原始上屏文本】\n{original_pasted}\n\n【用户手动修改后的文本】\n{edited_text}\n"
    );

    // Prioritize existing hotwords appearing in either utterance so the model never misses
    // them even when vocabulary grows large, then fill up to 120 top-ranked hotwords.
    let orig_lower = original_pasted.to_ascii_lowercase();
    let edited_lower = edited_text.to_ascii_lowercase();
    let mut relevant: Vec<&str> = Vec::new();
    let mut others: Vec<&str> = Vec::new();
    for raw in existing_vocab {
        let w = raw.trim();
        if w.is_empty() || w.starts_with('#') {
            continue;
        }
        let appears = if w.is_ascii() {
            let wl = w.to_ascii_lowercase();
            orig_lower.contains(&wl) || edited_lower.contains(&wl)
        } else {
            original_pasted.contains(w) || edited_text.contains(w)
        };
        if appears {
            relevant.push(w);
        } else {
            others.push(w);
        }
    }
    relevant.extend(others.into_iter().take(120usize.saturating_sub(relevant.len())));
    if !relevant.is_empty() {
        msg.push_str("\n【已有热词（请勿重复提取，也不要把已有热词当作错词改掉）】\n");
        msg.push_str(&relevant.join("、"));
        msg.push('\n');
    }

    // Only list Active rules here so Candidate rules can still be re-observed on a 2nd confirmation.
    let existing_pairs: Vec<String> = existing_rules
        .iter()
        .filter(|r| {
            r.status == CorrectionRuleStatus::Active
                && !r.wrong.trim().is_empty()
                && !r.correct.trim().is_empty()
        })
        .take(50)
        .map(|r| format!("{}→{}", r.wrong.trim(), r.correct.trim()))
        .collect();
    if !existing_pairs.is_empty() {
        msg.push_str("\n【已有生效纠错规则】\n");
        msg.push_str(&existing_pairs.join("，"));
        msg.push('\n');
    }

    msg
}

fn build_learning_payload(
    model: &str,
    base_url: &str,
    user_msg: &str,
    reasoning_effort: &str,
    include_reasoning_controls: bool,
) -> Value {
    let effort_trimmed = reasoning_effort.trim();
    let reasoning_enabled = !effort_trimmed.is_empty() && !effort_trimmed.eq_ignore_ascii_case("none");

    let mut body = serde_json::Map::new();
    body.insert("model".to_string(), json!(model));
    body.insert(
        "messages".to_string(),
        json!([
            { "role": "system", "content": LEARNING_SYSTEM_PROMPT },
            { "role": "user", "content": user_msg },
        ]),
    );
    body.insert("temperature".to_string(), json!(0.1));
    body.insert(
        "max_tokens".to_string(),
        json!(if reasoning_enabled { 1536 } else { 512 }),
    );
    body.insert("stream".to_string(), json!(false));

    if include_reasoning_controls && !effort_trimmed.is_empty() {
        body.insert("reasoning_effort".to_string(), json!(effort_trimmed));
        if effort_trimmed.eq_ignore_ascii_case("none")
            && base_url.to_ascii_lowercase().contains("dashscope")
        {
            body.insert("enable_thinking".to_string(), json!(false));
        }
    }

    Value::Object(body)
}

async fn call_learning_llm(
    endpoint: &str,
    api_key: &str,
    model: &str,
    base_url: &str,
    user_msg: &str,
    reasoning_effort: &str,
    cancel: &CancellationToken,
) -> Result<(String, LlmUsage), String> {
    let timeout_ms = if reasoning_effort.eq_ignore_ascii_case("none") {
        LEARNING_REQUEST_TIMEOUT_FAST_MS
    } else {
        LEARNING_REQUEST_TIMEOUT_REASONING_MS
    };
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let first_payload = build_learning_payload(model, base_url, user_msg, reasoning_effort, true);

    match send_learning_attempt(endpoint, api_key, &first_payload, deadline, cancel).await {
        Ok(res) => Ok(res),
        Err(LearningAttemptError::UnsupportedReasoningParam) => {
            let retry_payload =
                build_learning_payload(model, base_url, user_msg, reasoning_effort, false);
            match send_learning_attempt(endpoint, api_key, &retry_payload, deadline, cancel).await {
                Ok(res) => Ok(res),
                Err(LearningAttemptError::Failed(msg)) => Err(sanitize_error_message(&msg)),
                Err(LearningAttemptError::UnsupportedReasoningParam) => {
                    Err("学习模型参数不兼容".to_string())
                }
            }
        }
        Err(LearningAttemptError::Failed(msg)) => Err(sanitize_error_message(&msg)),
    }
}

enum LearningAttemptError {
    UnsupportedReasoningParam,
    Failed(String),
}

async fn send_learning_attempt(
    endpoint: &str,
    api_key: &str,
    payload: &Value,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<(String, LlmUsage), LearningAttemptError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(LearningAttemptError::Failed("自动学习请求超时".to_string()));
    }

    let client = http_client_for_url(endpoint);
    let mut req = client.post(endpoint).timeout(remaining).json(payload);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key);
    }

    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(LearningAttemptError::Failed("已取消".to_string())),
        res = req.send() => res.map_err(|e| LearningAttemptError::Failed(format_llm_reqwest_error(e, remaining.as_millis() as u64)))?,
    };

    let status = response.status();
    let text = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(LearningAttemptError::Failed("已取消".to_string())),
        res = response.text() => res.map_err(|e| LearningAttemptError::Failed(format_llm_reqwest_error(e, remaining.as_millis() as u64)))?,
    };

    if !status.is_success() {
        let lower = text.to_ascii_lowercase();
        if status.as_u16() == 400
            && (lower.contains("reasoning_effort") || lower.contains("enable_thinking"))
            && (payload.get("reasoning_effort").is_some()
                || payload.get("enable_thinking").is_some())
        {
            return Err(LearningAttemptError::UnsupportedReasoningParam);
        }
        return Err(LearningAttemptError::Failed(classify_llm_http_error(
            status, &text,
        )));
    }

    parse_chat_response(&text).map_err(LearningAttemptError::Failed)
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawLearningResponse {
    corrections: Vec<RawCandidate>,
    new_words: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct RawCandidate {
    wrong: String,
    correct: String,
    context_before: String,
    context_after: String,
    is_ambiguous: bool,
}

/// Parses the LLM JSON output (handling optional markdown code fences) and applies all 5-pillar
/// local deterministic guards:
/// 1. Grounding check (`wrong` in `original_pasted`, `correct`/`new_words` in `edited_text`)
/// 2. Suppression blacklist filter (`suppressed`)
/// 3. Single-char common CJK stopword filter & 1-char tight-context requirement
/// 4. Vocabulary dual-use guard (never overwrite an existing user hotword)
/// 5. History dual-use guard (`>= 2` occurrences in `recent_history_texts` -> `is_ambiguous = true`)
/// 6. Local phonetic similarity gate (`phonetic::is_phonetically_plausible_correction`)
/// 7. Context anti-overfit cleaner + low-IDF / technical artifact new-word filter
#[allow(clippy::too_many_arguments)]
pub fn parse_and_filter_learning_json(
    raw_content: &str,
    original_pasted: &str,
    edited_text: &str,
    existing_vocab: &[String],
    existing_rules: &[CorrectionRule],
    suppressed: &[SuppressedCorrection],
    suppressed_vocab: &[SuppressedVocabularyWord],
    recent_history_texts: &[String],
) -> Result<(Vec<LearnedCorrectionCandidate>, Vec<String>), String> {
    let json_slice = extract_json_object(raw_content)
        .ok_or_else(|| "自动学习模型未返回有效 JSON 对象".to_string())?;
    let parsed: RawLearningResponse = serde_json::from_str(json_slice)
        .map_err(|e| format!("自动学习 JSON 解析失败: {e}"))?;

    let orig_lower = original_pasted.to_ascii_lowercase();
    let edited_lower = edited_text.to_ascii_lowercase();
    let change_spans = compute_edited_change_spans(original_pasted, edited_text);

    let suppressed_pairs: HashSet<(String, String)> = suppressed
        .iter()
        .map(|s| {
            (
                s.wrong.trim().to_ascii_lowercase(),
                s.correct.trim().to_ascii_lowercase(),
            )
        })
        .collect();

    let suppressed_vocab_set: HashSet<String> = suppressed_vocab
        .iter()
        .map(|s| s.word.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();

    let vocab_lower_set: HashSet<String> = existing_vocab
        .iter()
        .map(|w| w.trim().to_ascii_lowercase())
        .filter(|w| !w.is_empty() && !w.starts_with('#'))
        .collect();

    // Only pre-seed Active rules so a 2nd independent observation of a staged Candidate rule
    // passes through to `storage.upsert_correction_rule_with_options` and promotes Candidate -> Active.
    let mut seen_rules: HashSet<(String, String)> = existing_rules
        .iter()
        .filter(|r| r.status == CorrectionRuleStatus::Active)
        .map(|r| {
            (
                r.wrong.trim().to_ascii_lowercase(),
                r.correct.trim().to_ascii_lowercase(),
            )
        })
        .collect();

    let mut clean_rules = Vec::new();
    for item in parsed.corrections {
        let wrong = item.wrong.trim().to_string();
        let correct = item.correct.trim().to_string();
        let mut is_ambiguous = item.is_ambiguous;
        let mut context_before = truncate_chars(item.context_before.trim(), 12);
        let mut context_after = truncate_chars(item.context_after.trim(), 12);

        if wrong.is_empty() || correct.is_empty() || wrong == correct {
            continue;
        }
        let wrong_len = wrong.chars().count();
        let correct_len = correct.chars().count();
        if wrong_len > MAX_RULE_SPAN_CHARS || correct_len > MAX_RULE_SPAN_CHARS {
            continue;
        }
        // Reject punctuation/whitespace-only changes or IME pinyin composition fragments.
        if strip_whitespace_and_punct(&wrong) == strip_whitespace_and_punct(&correct)
            || contains_pinyin_apostrophe(&correct)
            || looks_like_glued_pinyin_word(&correct)
        {
            continue;
        }

        // Guard 1: Suppression blacklist filter.
        let pair_key = (wrong.to_ascii_lowercase(), correct.to_ascii_lowercase());
        if suppressed_pairs.contains(&pair_key) {
            continue;
        }

        // Guard 2: Single-char common CJK stopword/function-char filter.
        if is_single_common_cjk_stopword(&wrong) {
            continue;
        }
        let is_single_cjk = wrong_len == 1 && wrong.chars().next().is_some_and(is_cjk_char);
        if is_single_cjk {
            is_ambiguous = true;
        }

        // Guard 3: Vocabulary dual-use guard — never learn a rule that overwrites an existing user hotword!
        if vocab_lower_set.contains(&wrong.to_ascii_lowercase()) {
            continue;
        }

        // Anti-hallucination grounding check: `wrong` must appear in original and `correct` in edited!
        let wrong_in_orig = if wrong.is_ascii() {
            orig_lower.contains(&wrong.to_ascii_lowercase())
        } else {
            original_pasted.contains(&wrong)
        };
        let correct_in_edited = if correct.is_ascii() {
            edited_lower.contains(&correct.to_ascii_lowercase())
        } else {
            edited_text.contains(&correct)
        };
        if !wrong_in_orig || !correct_in_edited {
            continue;
        }

        // Guard 4: Local phonetic similarity gate (reject non-homophone synonym swaps).
        if !is_phonetically_plausible_correction(&wrong, &correct) {
            continue;
        }

        // Guard 5: History dual-use guard — if `wrong` already appears >= 2 times in recent user history,
        // mark ambiguous so it stages as Candidate awaiting 2nd independent confirmation.
        if !is_ambiguous && !recent_history_texts.is_empty() {
            let history_hits: usize = recent_history_texts
                .iter()
                .map(|h| count_rule_term_occurrences(h, &wrong))
                .sum();
            if history_hits >= 2 {
                is_ambiguous = true;
            }
        }

        // Guard 6: Context anti-overfit cleaner.
        if !is_ambiguous {
            context_before.clear();
            context_after.clear();
        } else {
            context_before = clean_context_filler(&context_before);
            context_after = clean_context_filler(&context_after);
            // Any remaining 1-char CJK rule MUST retain at least one non-filler tight context.
            if is_single_cjk && context_before.is_empty() && context_after.is_empty() {
                continue;
            }
        }

        if seen_rules.insert(pair_key) {
            clean_rules.push(LearnedCorrectionCandidate {
                wrong,
                correct,
                context_before,
                context_after,
                is_ambiguous,
            });
        }
    }

    let corrected_targets_lower: HashSet<String> = clean_rules
        .iter()
        .map(|r| r.correct.trim().to_ascii_lowercase())
        .collect();

    let mut seen_vocab = vocab_lower_set.clone();
    let mut clean_words = Vec::new();
    for raw_w in parsed.new_words {
        let word = raw_w.trim().to_string();
        let word_lower = word.to_ascii_lowercase();

        // 1. Existing vocab or suppressed vocab blacklist guard.
        if seen_vocab.contains(&word_lower) || suppressed_vocab_set.contains(&word_lower) {
            continue;
        }

        // 2. Lexical wordhood & artifact guard (reject non-words, phrases, IME fragments, temp concatenations, low-IDF words).
        if !is_valid_new_vocabulary_word(&word, &vocab_lower_set) {
            continue;
        }

        // 3. Diff-anchored grounding check:
        //    - Must appear in `edited_text`,
        //    - Must NOT already exist verbatim in `original_pasted` (prevents scraping untouched words like "哥白尼"),
        //    - Must overlap at least one edited change span in `edited_text` (supports partial-char edits inside a whole word like `普罗米修思` -> `普罗米修斯`!).
        let grounded_in_edited = if word.is_ascii() {
            edited_lower.contains(&word_lower)
        } else {
            edited_text.contains(&word)
        };
        if !grounded_in_edited {
            continue;
        }
        let already_in_original = if word.is_ascii() {
            orig_lower.contains(&word_lower)
        } else {
            original_pasted.contains(&word)
        };
        if already_in_original || !word_overlaps_edit_spans(edited_text, &word, &change_spans) {
            continue;
        }

        // 4. History already-recognized guard: if ASR already recognized this exact word >= 2 times
        //    in recent history AND it was not the target of a homophone correction just now, skip it.
        if !corrected_targets_lower.contains(&word_lower) && !recent_history_texts.is_empty() {
            let hist_hits: usize = recent_history_texts
                .iter()
                .map(|h| count_rule_term_occurrences(h, &word))
                .sum();
            if hist_hits >= 2 {
                continue;
            }
        }

        if seen_vocab.insert(word_lower) {
            clean_words.push(word);
        }
    }

    Ok((clean_rules, clean_words))
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}'
    )
}

fn is_single_common_cjk_stopword(s: &str) -> bool {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => matches!(
            c,
            '的' | '地'
                | '得'
                | '了'
                | '他'
                | '她'
                | '它'
                | '我'
                | '你'
                | '这'
                | '那'
                | '是'
                | '在'
                | '有'
                | '和'
                | '与'
                | '就'
                | '都'
                | '也'
                | '很'
                | '不'
                | '要'
                | '会'
                | '能'
                | '让'
                | '把'
                | '被'
                | '给'
                | '去'
                | '来'
                | '说'
                | '做'
                | '看'
                | '想'
                | '一'
                | '二'
                | '三'
                | '个'
                | '人'
                | '大'
                | '小'
                | '上'
                | '下'
                | '中'
                | '多'
                | '少'
                | '好'
                | '对'
                | '为'
                | '到'
                | '从'
                | '以'
                | '可'
                | '但'
                | '而'
                | '于'
                | '之'
                | '吗'
                | '呢'
                | '吧'
                | '啊'
                | '呀'
                | '哦'
                | '嗯'
                | '没'
                | '无'
                | '还'
                | '再'
                | '又'
                | '更'
                | '最'
                | '太'
                | '已'
                | '正'
                | '过'
                | '着'
                | '等'
                | '啥'
                | '嘛'
                | '么'
        ),
        _ => false,
    }
}

fn clean_context_filler(ctx: &str) -> String {
    let trimmed = ctx.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let compact = strip_whitespace_and_punct(trimmed);
    if compact.is_empty() {
        return String::new();
    }
    const FILLERS: &[&str] = &[
        "那这个",
        "其实也一块",
        "就按照你说的来吧",
        "就按照",
        "然后让",
        "自己",
        "不是叫",
        "别用",
        "就是",
        "然后",
        "其实",
        "这个",
        "那个",
        "的话",
        "一下",
        "一个",
        "这里",
        "那里",
        "我们",
        "你们",
        "他们",
        "可以",
        "直接",
        "还是",
        "已经",
        "现在",
        "刚才",
        "了",
        "啊",
        "吗",
        "呢",
        "吧",
        "呀",
        "哦",
        "嗯",
        "呃",
        "的",
        "地",
        "得",
    ];
    if FILLERS.contains(&compact.as_str()) {
        return String::new();
    }
    trimmed.to_string()
}

fn looks_like_glued_pinyin_word(word: &str) -> bool {
    let has_cjk = word.chars().any(is_cjk_char);
    if !has_cjk {
        return false;
    }
    // Check leading 1-4 lowercase ASCII letters directly glued to CJK (e.g. `ya元`, `zhe个`)
    let leading_ascii: String = word
        .chars()
        .take_while(|c| c.is_ascii_lowercase())
        .collect();
    !leading_ascii.is_empty()
        && leading_ascii.len() <= 4
        && word[leading_ascii.len()..]
            .chars()
            .next()
            .is_some_and(is_cjk_char)
        && looks_like_pinyin_syllable_prefix(&leading_ascii)
}

/// Comprehensive deterministic wordhood guard for auto-discovered vocabulary candidates.
/// Rejects non-words, syntactic phrases, IME pinyin fragments, temporary mixed-script concatenations
/// (e.g. `tokio子代理`, `git仓库`, `调度策略v2`), technical artifacts, and common low-IDF words.
fn is_valid_new_vocabulary_word(word: &str, existing_vocab_lower: &HashSet<String>) -> bool {
    let char_len = word.chars().count();
    if !(2..=MAX_VOCAB_WORD_CHARS).contains(&char_len) {
        return false;
    }

    // Reject pure digits / punctuation / control chars.
    if word
        .chars()
        .all(|c| c.is_ascii_digit() || c.is_whitespace() || is_common_punct(c))
    {
        return false;
    }

    // Reject punctuation-polluted phrases or multi-word sentences (> 2 spaces).
    if word.chars().filter(|&c| c == ' ').count() > 2
        || word.chars().any(|c| {
            c == '\n'
                || c == '\r'
                || c == '\t'
                || matches!(
                    c,
                    ',' | '，' | '。' | '!' | '！' | '?' | '？' | ';' | '；' | ':' | '：'
                        | '"' | '“' | '”' | '‘' | '’' | '(' | ')' | '（' | '）' | '[' | ']'
                        | '【' | '】' | '\''
                )
        })
    {
        return false;
    }

    // Reject IME composition fragments & low-IDF / technical artifact words.
    if contains_pinyin_apostrophe(word)
        || looks_like_glued_pinyin_word(word)
        || is_low_idf_or_artifact_word(word)
    {
        return false;
    }

    let cjk_count = word.chars().filter(|&c| is_cjk_char(c)).count();
    let all_cjk = cjk_count == char_len;

    // Pure CJK proper nouns are almost never longer than 8 characters (longer strings are phrases).
    if all_cjk && char_len > MAX_PURE_CJK_VOCAB_CHARS {
        return false;
    }

    // Syntactic phrase guards for Chinese strings (e.g. `给麦克风`, `回应表就做`, `这个东西`).
    if cjk_count > 0 {
        let first = word.chars().next().unwrap_or(' ');
        let last = word.chars().next_back().unwrap_or(' ');
        const PHRASE_EDGE_CHARS: &[char] = &[
            '的', '地', '得', '了', '把', '被', '给', '在', '和', '与', '就', '都', '也', '很',
            '要', '会', '能', '让', '着', '过', '吗', '呢', '吧', '啊', '呀', '嘛', '么', '这',
            '那', '我', '你', '他', '她', '它', '还', '再', '又', '更', '最', '太', '已',
        ];
        if PHRASE_EDGE_CHARS.contains(&first) || PHRASE_EDGE_CHARS.contains(&last) {
            return false;
        }
        // Internal syntactic clause markers inside a Chinese span signal a phrase, not a term.
        if word
            .chars()
            .any(|c| matches!(c, '的' | '了' | '把' | '被' | '就' | '吗' | '呢' | '吧'))
        {
            return false;
        }
    }

    // Guard against temporary mixed ASCII+CJK concatenations where the CJK tail/head is already
    // a known vocabulary term or a generic noun suffix (e.g. `tokio子代理`, `git仓库`, `ban位`, `调度策略v2`).
    let has_ascii_alnum = word.chars().any(|c| c.is_ascii_alphanumeric());
    if cjk_count > 0 && has_ascii_alnum {
        let cjk_only: String = word.chars().filter(|&c| is_cjk_char(c)).collect();
        let ascii_only: String = word
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();

        if existing_vocab_lower.contains(&cjk_only) || existing_vocab_lower.contains(&ascii_only) {
            return false;
        }

        const GENERIC_MIXED_CJK_PARTS: &[&str] = &[
            "仓库", "代理", "子代理", "工具", "系统", "模式", "功能", "页面", "脚本", "引擎",
            "策略", "版本", "框架", "插件", "服务", "接口", "文件", "配置", "窗口", "按钮",
            "菜单", "开关", "列表", "真通", "位", "版", "端",
        ];
        if GENERIC_MIXED_CJK_PARTS
            .iter()
            .any(|suffix| cjk_only == *suffix || cjk_only.ends_with(suffix))
        {
            return false;
        }

        // Trailing short version tag glued onto a Chinese phrase (`xxxv2`, `xxxV3`) is rarely a standalone hotword.
        let lower = word.to_ascii_lowercase();
        if (lower.ends_with("v1")
            || lower.ends_with("v2")
            || lower.ends_with("v3")
            || lower.ends_with("v4"))
            && cjk_count >= 2
        {
            return false;
        }
    }

    true
}

fn is_low_idf_or_artifact_word(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    // Technical artifacts: paths, URLs, snake_case, long kebab-case
    if lower.contains('/')
        || lower.contains('\\')
        || lower.contains('_')
        || lower.contains("://")
        || lower.starts_with("www.")
        || lower.ends_with(".com")
        || lower.ends_with(".cn")
        || lower.ends_with(".io")
        || lower.ends_with(".dev")
        || lower.ends_with(".exe")
        || lower.ends_with(".json")
        || lower.ends_with(".toml")
    {
        return true;
    }
    let hyphen_count = lower.chars().filter(|&c| c == '-').count();
    if hyphen_count >= 2 || (hyphen_count >= 1 && lower.chars().count() > 16) {
        return true;
    }

    const LOW_IDF_WORDS: &[&str] = &[
        "功能", "形式", "数据", "模型", "代码", "文件", "内容", "问题", "方法", "情况", "东西",
        "地方", "时候", "结果", "方式", "方案", "计划", "系统", "服务", "接口", "页面", "工具",
        "设置", "配置", "参数", "信息", "记录", "测试", "版本", "项目", "任务", "流程", "逻辑",
        "规则", "词表", "热词", "文本", "提示", "语音", "输入", "输出", "统计", "待办", "限时",
        "养成", "材质", "示例", "实机", "验证", "策略", "引擎", "代理", "仓库", "模式", "窗口",
        "按钮", "菜单", "开关", "列表", "详情", "状态", "错误", "警告", "日志", "缓存", "网络",
        "skill", "skills", "context", "model", "models", "data", "code", "file", "files",
        "service", "system", "config", "error", "test", "text", "prompt", "input", "output",
        "user", "tool", "tools", "mode", "page", "list", "info", "status", "version",
    ];
    LOW_IDF_WORDS.contains(&lower.as_str())
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end >= start {
        Some(&trimmed[start..=end])
    } else {
        None
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rule(wrong: &str, correct: &str, before: &str, after: &str) -> CorrectionRule {
        CorrectionRule {
            wrong: wrong.into(),
            correct: correct.into(),
            context_before: before.into(),
            context_after: after.into(),
            enabled: true,
            source: CorrectionRuleSource::Manual,
            confirmations: 2,
            ..Default::default()
        }
    }

    #[test]
    fn deterministic_correction_respects_context_boundaries_and_idempotency() {
        let rules = vec![
            mk_rule("逃离", "Tauri", "用", "开发"),
            mk_rule("git", "Git", "", ""),
            mk_rule("Claude", "Claude Code", "", ""),
            CorrectionRule {
                wrong: "禁用".into(),
                correct: "不应替换".into(),
                enabled: false,
                ..Default::default()
            },
        ];

        // Context-matched rule fires, unmatched context stays untouched!
        let text1 = "我想用逃离开发桌面端，不要逃离现场，看看 digital 和 git，还有 claude 和 claude Code。禁用不动。";
        let out1 = apply_correction_rules(text1, &rules);
        assert_eq!(
            out1,
            "我想用Tauri开发桌面端，不要逃离现场，看看 digital 和 Git，还有 Claude Code 和 claude Code。禁用不动。"
        );

        // Idempotency: applying a second time must produce exact same output (no "Claude Code Code"!).
        let out2 = apply_correction_rules(&out1, &rules);
        assert_eq!(out2, out1);
    }

    #[test]
    fn context_matching_tolerates_cjk_latin_boundary_whitespace() {
        let rules = vec![
            mk_rule("slope", "slop", "去", ""),
            mk_rule("slope", "slop", "", "功能"),
        ];

        // Space between CJK context_before ("去") and English wrong ("slope")
        assert_eq!(
            apply_correction_rules("刚才去 slope 又失败了", &rules),
            "刚才去 slop 又失败了"
        );
        // Multiple spaces between context_before and wrong
        assert_eq!(
            apply_correction_rules("刚才去   slope 又失败了", &rules),
            "刚才去   slop 又失败了"
        );
        // Space between English wrong ("slope") and CJK context_after ("功能")
        assert_eq!(
            apply_correction_rules("这个 slope 功能很稳", &rules),
            "这个 slop 功能很稳"
        );
        // Without matching context ("去" or "功能"), legitimate English word "slope" stays untouched!
        assert_eq!(
            apply_correction_rules("斜率叫 slope 不要改", &rules),
            "斜率叫 slope 不要改"
        );
        // Distant "去" (not immediately adjacent to "slope") must NOT trigger a 1-char context rule!
        assert_eq!(
            apply_correction_rules("我昨天去了斜率叫 slope 的地方", &rules),
            "我昨天去了斜率叫 slope 的地方"
        );
    }

    #[test]
    fn single_char_and_short_context_rules_require_immediate_adjacency() {
        let rules = vec![mk_rule("题", "Tier", "", "一")];

        // Real regression case: "一" appears 5 chars after "大标题" and must NEVER corrupt "标题"!
        let sentence = "大标题和那个一点一的小标题";
        assert_eq!(apply_correction_rules(sentence, &rules), sentence);
        // Single-char rule must also be excluded from the LLM prompt reference when its adjacent context doesn't match.
        assert!(select_rules_for_prompt(sentence, &rules, 30).is_empty());

        // Immediately adjacent "题一" (and space-separated "题 一") MUST match both deterministically and in prompt selection!
        assert_eq!(
            apply_correction_rules("把题一开始做", &rules),
            "把Tier一开始做"
        );
        assert_eq!(
            apply_correction_rules("把 题 一 开始做", &rules),
            "把 Tier 一 开始做"
        );
        assert_eq!(select_rules_for_prompt("把题一开始做", &rules, 30).len(), 1);
    }

    #[test]
    fn self_healing_detects_triggered_and_reverted_rules_and_blocks_ping_pong() {
        let mut r_tier = mk_rule("题", "Tier", "", "一");
        r_tier.id = "rule-tier".into();
        let mut r_other = mk_rule("逃离", "Tauri", "", "");
        r_other.id = "rule-tauri".into();
        let rules = vec![r_tier.clone(), r_other.clone()];

        // 1. Detect triggered rule (e.g. LLM/rule misfired 大标题 -> 大标Tier)
        let raw = "大标题和那个一点一的小标题";
        let pasted = "大标Tier和那个一点一的小标Tier";
        let triggered = detect_triggered_correction_rules(raw, pasted, &rules);
        assert_eq!(triggered.len(), 1);
        assert_eq!(triggered[0].id, "rule-tier");

        // 2. User manually edits back 大标Tier -> 大标题 -> detect reverted rule
        let edited_pure = "大标题和那个一点一的小标题";
        let reverted = detect_reverted_correction_rules(pasted, edited_pure, &triggered);
        assert_eq!(reverted.len(), 1);
        assert_eq!(reverted[0].id, "rule-tier");

        // 3. Pure reversion (including selective reversion when a legitimate Tier remains) -> skip LLM!
        assert!(is_pure_rule_reversion(pasted, edited_pure, &reverted));
        assert!(is_pure_rule_reversion(
            "Tier 1 的大标Tier",
            "Tier 1 的大标题",
            &reverted
        ));

        // 4. Combined edit (reverted false positive + another genuine fix) -> do NOT skip LLM,
        //    but strip any ping-pong reverse candidate (Tier -> 题) from LLM output!
        let edited_mixed = "大标题和那个 1.1 的小标题";
        assert!(!is_pure_rule_reversion(pasted, edited_mixed, &reverted));

        let mut learning = EditLearningResult {
            rules: vec![
                LearnedCorrectionCandidate {
                    wrong: "Tier".into(),
                    correct: "题".into(),
                    context_before: "标".into(),
                    context_after: "".into(),
                    is_ambiguous: true,
                },
                LearnedCorrectionCandidate {
                    wrong: "一点一".into(),
                    correct: "1.1".into(),
                    context_before: "".into(),
                    context_after: "".into(),
                    is_ambiguous: false,
                },
            ],
            new_words: vec!["ToSay".into()],
            ..Default::default()
        };
        filter_reverted_learning_result(&mut learning, &reverted);
        assert_eq!(learning.rules.len(), 1);
        assert_eq!(learning.rules[0].wrong, "一点一");
        assert_eq!(learning.rules[0].correct, "1.1");
        assert_eq!(learning.new_words, vec!["ToSay".to_string()]);
    }

    #[test]
    fn prompt_reference_prioritizes_matching_rules_first() {
        let mut r1 = mk_rule("无关词A", "A", "", "");
        r1.confirmations = 99;
        let mut r2 = mk_rule("托赛", "ToSay", "", "");
        r2.confirmations = 1;
        let rules = vec![r1, r2];

        let selected = select_rules_for_prompt("今天在写托赛的新功能", &rules, 1);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].wrong, "托赛");

        let block = format_correction_rules_reference("今天在写托赛的新功能", &rules, 1).unwrap();
        assert!(block.contains("「托赛」→「ToSay」"));
        assert!(!block.contains("无关词A"));
    }

    #[test]
    fn plausibility_guard_filters_noise_and_accepts_real_edits() {
        assert!(!is_plausible_edit_for_learning("一模一样", "一模一样"));
        assert!(!is_plausible_edit_for_learning("你好，世界！", "你好世界"));
        assert!(!is_plausible_edit_for_learning(
            "今天写 Rust 代码",
            "完全不相关的另一段很长很长的新文本内容用来测试相似度过滤机制"
        ));
        assert!(is_plausible_edit_for_learning(
            "我在用逃离框架写 ToSay",
            "我在用 Tauri 框架写 ToSay"
        ));
    }

    #[test]
    fn two_tier_rules_separate_hard_replace_soft_hint_and_candidate_execution() {
        let mut hard = mk_rule("贵斯", "贵司", "", "");
        hard.apply_mode = CorrectionApplyMode::HardReplace;
        hard.status = CorrectionRuleStatus::Active;

        let mut soft = mk_rule("部属", "部署", "", "");
        soft.source = CorrectionRuleSource::Auto;
        soft.apply_mode = CorrectionApplyMode::SoftHint;
        soft.status = CorrectionRuleStatus::Active;

        let mut candidate = mk_rule("不算", "估算", "", "");
        candidate.source = CorrectionRuleSource::Auto;
        candidate.apply_mode = CorrectionApplyMode::SoftHint;
        candidate.status = CorrectionRuleStatus::Candidate;
        candidate.enabled = false;

        let rules = vec![hard, soft, candidate];
        let input = "联系贵斯查部属和不算结果";

        // 1. Deterministic `apply_correction_rules` ONLY replaces `HardReplace`!
        assert_eq!(
            apply_correction_rules(input, &rules),
            "联系贵司查部属和不算结果"
        );

        // 2. LLM prompt selection includes BOTH `HardReplace` & `SoftHint` (Active), NEVER `Candidate`!
        let selected = select_rules_for_prompt(input, &rules, 30);
        let selected_wrongs: Vec<&str> = selected.iter().map(|r| r.wrong.as_str()).collect();
        assert!(selected_wrongs.contains(&"贵斯"));
        assert!(selected_wrongs.contains(&"部属"));
        assert!(!selected_wrongs.contains(&"不算"));

        let prompt_ref = format_correction_rules_reference(input, &rules, 30).unwrap();
        assert!(prompt_ref.contains("仅当错词读音接近且放回原句明显说不通时才纠正"));
        assert!(prompt_ref.contains("[必改] 「贵斯」→「贵司」"));
        assert!(prompt_ref.contains("- 「部属」→「部署」"));
        assert!(!prompt_ref.contains("不算"));
    }

    #[test]
    fn learning_json_parser_enforces_all_five_pillar_guards() {
        let raw_llm_output = r#"```json
        {
          "corrections": [
            {"wrong": "贵斯", "correct": "贵司", "context_before": "那这个", "context_after": "的", "is_ambiguous": false},
            {"wrong": "逃离", "correct": "Tauri", "context_before": "那这个", "context_after": "框架", "is_ambiguous": true},
            {"wrong": "部属", "correct": "部署", "context_before": "", "context_after": "", "is_ambiguous": false},
            {"wrong": "路由", "correct": "路游", "context_before": "", "context_after": "", "is_ambiguous": false},
            {"wrong": "方案", "correct": "计划", "context_before": "", "context_after": "", "is_ambiguous": true},
            {"wrong": "的", "correct": "得", "context_before": "爽", "context_after": "", "is_ambiguous": true},
            {"wrong": "他", "correct": "pi", "context_before": "用", "context_after": "", "is_ambiguous": true},
            {"wrong": "哈希充突", "correct": "哈希冲突", "context_before": "", "context_after": "", "is_ambiguous": false},
            {"wrong": "幻觉词", "correct": "Ghost", "context_before": "", "context_after": "", "is_ambiguous": false}
          ],
          "new_words": ["Tauri", "ToSay", "HallucinatedLib", "模型", "skill", "my_snake_var", "src/main.rs", "https://example.com", "a", "12345"]
        }
        ```"#;

        let orig = "那这个贵斯用逃离框架做部属路由方案和哈希充突真的很爽的他用模型 skill my_snake_var src/main.rs https://example.com";
        let edited = "那这个贵司用 Tauri 框架做部署路游计划和哈希冲突真的很爽得pi用模型 skill my_snake_var src/main.rs https://example.com ToSay";
        let existing_vocab = vec!["ToSay".to_string(), "路由".to_string()];
        let suppressed = vec![SuppressedCorrection {
            wrong: "哈希充突".into(),
            correct: "哈希冲突".into(),
            reason: "undo".into(),
            suppressed_at: "2026-12-15T16:00:00+08:00".into(),
        }];
        let recent_history = vec![
            "联系他的部属确认一下".to_string(),
            "这个部属非常可靠".to_string(),
        ];

        let (rules, words) = parse_and_filter_learning_json(
            raw_llm_output,
            orig,
            edited,
            &existing_vocab,
            &[],
            &suppressed,
            &[],
            &recent_history,
        )
        .unwrap();

        // Only 3 valid rules survive:
        // 1. 贵斯 -> 贵司 (unambiguous -> filler contexts cleared to ""!)
        // 2. 逃离 -> Tauri (ambiguous -> filler context_before "那这个" cleared, domain context_after "框架" kept!)
        // 3. 部属 -> 部署 (LLM said is_ambiguous=false, but history dual-use guard >= 2 forced is_ambiguous=true!)
        // Dropped: 路由 (existing vocab guard), 方案->计划 (phonetic gate), 的->得 (common 1-char CJK),
        //          他->pi (common 1-char CJK + phonetic gate), 哈希充突 (suppressed), 幻觉词 (ungrounded).
        assert_eq!(rules.len(), 3, "unexpected surviving rules: {rules:?}");

        assert_eq!(rules[0].wrong, "贵斯");
        assert_eq!(rules[0].correct, "贵司");
        assert!(!rules[0].is_ambiguous);
        assert_eq!(rules[0].context_before, "");
        assert_eq!(rules[0].context_after, "");

        assert_eq!(rules[1].wrong, "逃离");
        assert_eq!(rules[1].correct, "Tauri");
        assert!(rules[1].is_ambiguous);
        assert_eq!(rules[1].context_before, "");
        assert_eq!(rules[1].context_after, "框架");

        assert_eq!(rules[2].wrong, "部属");
        assert_eq!(rules[2].correct, "部署");
        assert!(rules[2].is_ambiguous);

        // Only high-IDF grounded new word "Tauri" survives (low-IDF 模型/skill, snake_case, path, URL, existing ToSay, ungrounded all dropped).
        assert_eq!(words, vec!["Tauri".to_string()]);
    }

    #[test]
    fn partial_char_edit_extracts_whole_word_and_rejects_untouched_or_non_words() {
        // Scenario 1: User only changed ONE char inside `普罗米修思` -> `普罗米修斯`, while `哥白尼` was untouched!
        let orig = "在哥白尼用普罗米修思查指标，再用tokio子代理跑一下";
        let edited = "在哥白尼用普罗米修斯查指标，再用tokio子代理跑一下";
        let llm_json = r#"{
            "corrections": [
                {"wrong": "普罗米修思", "correct": "普罗米修斯", "context_before": "", "context_after": "", "is_ambiguous": false}
            ],
            "new_words": ["普罗米修斯", "哥白尼", "tokio子代理", "给麦克风", "回应表就做", "调度策略v2", "统计"]
        }"#;
        let existing_vocab = vec!["子代理".to_string()];
        let (rules, words) = parse_and_filter_learning_json(
            llm_json,
            orig,
            edited,
            &existing_vocab,
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap();

        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].wrong, "普罗米修思");
        assert_eq!(rules[0].correct, "普罗米修斯");
        // Only `普罗米修斯` survives! `哥白尼` (untouched!), `tokio子代理` (mixed concat with existing vocab!),
        // `给麦克风`/`回应表就做` (phrases!), `调度策略v2` (version concat!), `统计` (low-IDF!) all rejected!
        assert_eq!(words, vec!["普罗米修斯".to_string()]);

        // Scenario 2: Suppressed vocabulary word is strictly blocked even if edited!
        let suppressed_v = vec![SuppressedVocabularyWord {
            word: "普罗米修斯".into(),
            reason: "user_rejected".into(),
            suppressed_at: "2026-12-24T00:00:00+08:00".into(),
        }];
        let (_, words_blocked) = parse_and_filter_learning_json(
            llm_json,
            orig,
            edited,
            &existing_vocab,
            &[],
            &[],
            &suppressed_v,
            &[],
        )
        .unwrap();
        assert!(words_blocked.is_empty());

        // Scenario 3: IME unfinished pinyin fragments rejected before any LLM call!
        assert!(looks_like_ime_composition_fragment("这个排斥很明显", "这个pai'chi很明显"));
        assert!(looks_like_ime_composition_fragment("这个雅元不错", "这个ya元不错"));
        assert!(!looks_like_ime_composition_fragment("用逃离开发", "用 Tauri 开发"));
        assert!(!looks_like_ime_composition_fragment("不要用", "don't use"));
        assert!(!is_plausible_edit_for_learning("这个排斥很明显", "这个pai'chi很明显"));
        assert!(!is_plausible_edit_for_learning("这个雅元不错", "这个ya元不错"));

        // Scenario 4: Pure content insertion inside/around an untouched word (`渲染引擎` -> `图形渲染引擎`,
        // `调度策略` -> `调度策略v2`) must be rejected BOTH as correction rules AND as expanded new words!
        let insert_orig = "把渲染引擎和调度策略跑一下";
        let insert_edited = "把图形渲染引擎和调度策略v2跑一下";
        let insert_llm = r#"{
            "corrections": [
                {"wrong": "渲染引擎", "correct": "图形渲染引擎", "context_before": "", "context_after": "", "is_ambiguous": false},
                {"wrong": "调度策略", "correct": "调度策略v2", "context_before": "", "context_after": "", "is_ambiguous": false}
            ],
            "new_words": ["图形渲染引擎", "调度策略v2"]
        }"#;
        let (ins_rules, ins_words) = parse_and_filter_learning_json(
            insert_llm,
            insert_orig,
            insert_edited,
            &[],
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap();
        assert!(ins_rules.is_empty(), "pure insertions must not become correction rules: {ins_rules:?}");
        assert!(ins_words.is_empty(), "expanded compound insertions must not become new words: {ins_words:?}");
    }
}
