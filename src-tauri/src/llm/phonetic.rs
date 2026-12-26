use pinyin::ToPinyinMulti;

/// Determines whether `(wrong, correct)` is a phonetically plausible ASR misrecognition
/// (Mandarin homophone/near-homophone, English spelling/homophone, or CJK↔English transliteration),
/// filtering out semantic synonym rewrites (`方案→计划`, `删除→去掉`, `React→Vue`, `他→pi`).
pub fn is_phonetically_plausible_correction(wrong: &str, correct: &str) -> bool {
    let w_raw = wrong.trim();
    let c_raw = correct.trim();
    if w_raw.is_empty() || c_raw.is_empty() || w_raw == c_raw {
        return false;
    }

    // Reject pure content insertion/deletion expansions (e.g. `渲染引擎 -> 图形渲染引擎`,
    // `表就做 -> 回应表就做`, `调度策略 -> 调度策略v2`, `Visual -> Visual Studio`),
    // where the user merely supplemented or trimmed words rather than fixing an ASR misrecognition.
    // Still allow pure case/whitespace normalization (`tauri -> Tauri`, `A G I -> AGI`) and
    // minor 1-2 char single-word ASCII spelling edits (`slope -> slop`).
    if is_pure_content_expansion_or_trim(w_raw, c_raw) {
        return false;
    }

    // Strip identical surrounding prefix/suffix when BOTH cores stay non-empty so shared words
    // (e.g. `苹果模型 → 手机模型`, `React框架 → Vue框架`) cannot mask an unrelated core swap.
    let (w, c) = strip_common_affixes(w_raw, c_raw);

    let w_has_cjk = w.chars().any(is_cjk);
    let c_has_cjk = c.chars().any(is_cjk);
    let w_has_ascii = w.chars().any(|ch| ch.is_ascii_alphanumeric());
    let c_has_ascii = c.chars().any(|ch| ch.is_ascii_alphanumeric());

    // 1. Pure CJK ↔ Pure CJK
    if w_has_cjk && c_has_cjk && !w_has_ascii && !c_has_ascii {
        return is_cjk_phonetically_similar(w, c);
    }

    // 2. Pure ASCII ↔ Pure ASCII
    if !w_has_cjk && !c_has_cjk && w_has_ascii && c_has_ascii {
        return is_ascii_phonetically_similar(w, c);
    }

    // 3. Mixed CJK ↔ ASCII or Mixed ↔ Mixed
    is_cross_lingual_phonetically_similar(w, c)
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '\u{F900}'..='\u{FAFF}'
    )
}

/// Returns true when `(a, b)` is purely inserting or deleting extra content inside/around an
/// untouched base term (e.g. `渲染引擎` -> `图形渲染引擎`, `调度策略` -> `调度策略v2`,
/// `表就做` -> `回应表就做`, `Visual` -> `Visual Studio`), rather than substituting a misheard span.
fn is_pure_content_expansion_or_trim(a: &str, b: &str) -> bool {
    let compact_a: String = a
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    let compact_b: String = b
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();

    // Pure case or whitespace normalization (`A G I -> AGI`, `tauri -> Tauri`) is legitimate.
    if compact_a == compact_b {
        return false;
    }

    let ca: Vec<char> = compact_a.chars().collect();
    let cb: Vec<char> = compact_b.chars().collect();

    let mut prefix = 0usize;
    while prefix < ca.len() && prefix < cb.len() && ca[prefix] == cb[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < ca.len()
        && suffix + prefix < cb.len()
        && ca[ca.len() - 1 - suffix] == cb[cb.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let rem_a = ca.len() - prefix - suffix;
    let rem_b = cb.len() - prefix - suffix;

    // Not a pure insertion/deletion (at least one char was actually substituted).
    if rem_a > 0 && rem_b > 0 {
        return false;
    }

    let any_cjk = ca.iter().any(|&c| is_cjk(c)) || cb.iter().any(|&c| is_cjk(c));
    if any_cjk {
        // For CJK / mixed-script terms, purely inserting/removing characters while keeping
        // the entire original base verbatim is user supplementation/trimming, not a homophone error.
        return true;
    }

    // For pure ASCII: allow tiny single-word spelling diffs (e.g. `slope -> slop`, `claud -> Claude`),
    // but reject adding/removing a whole extra space-separated word (`Claude -> Claude Code`) or >= 3 chars.
    let diff_chars = rem_a.max(rem_b);
    let words_a = a.split_whitespace().count();
    let words_b = b.split_whitespace().count();
    words_a != words_b || diff_chars >= 3
}

fn strip_common_affixes<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    // Only strip common prefix/suffix at CJK or whitespace boundaries — never split inside
    // a single ASCII word or acronym (e.g. keep `ESR` vs `ASR` intact instead of stripping `SR`).
    let mut prefix_bytes = 0usize;
    let mut safe_prefix_bytes = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca == cb {
            prefix_bytes += ca.len_utf8();
            if is_cjk(ca) || ca.is_whitespace() {
                safe_prefix_bytes = prefix_bytes;
            }
        } else {
            break;
        }
    }
    let a_rem = &a[safe_prefix_bytes..];
    let b_rem = &b[safe_prefix_bytes..];

    let mut suffix_bytes = 0usize;
    let mut safe_suffix_bytes = 0usize;
    for (ca, cb) in a_rem.chars().rev().zip(b_rem.chars().rev()) {
        if ca == cb {
            suffix_bytes += ca.len_utf8();
            if is_cjk(ca) || ca.is_whitespace() {
                safe_suffix_bytes = suffix_bytes;
            }
        } else {
            break;
        }
    }
    let a_core = a_rem[..a_rem.len() - safe_suffix_bytes].trim();
    let b_core = b_rem[..b_rem.len() - safe_suffix_bytes].trim();

    if a_core.is_empty() || b_core.is_empty() {
        (a, b)
    } else {
        (a_core, b_core)
    }
}

// ---------------------------------------------------------------------------
// Case 1: Pure CJK ↔ Pure CJK (Mandarin fuzzy phonology + polyphone alignment)
// ---------------------------------------------------------------------------

fn is_cjk_phonetically_similar(a: &str, b: &str) -> bool {
    let chars_a: Vec<char> = a.chars().filter(|&c| is_cjk(c)).collect();
    let chars_b: Vec<char> = b.chars().filter(|&c| is_cjk(c)).collect();
    if chars_a.is_empty() || chars_b.is_empty() {
        return false;
    }

    let len_a = chars_a.len();
    let len_b = chars_b.len();
    if len_a.abs_diff(len_b) > 1.max(len_a.min(len_b)) {
        return false;
    }

    let readings_a: Vec<Vec<&'static str>> = chars_a.iter().map(|&c| char_pinyins(c)).collect();
    let readings_b: Vec<Vec<&'static str>> = chars_b.iter().map(|&c| char_pinyins(c)).collect();

    // DP sequence alignment maximizing sum of per-syllable phonetic similarities.
    let mut dp = vec![vec![0.0_f64; len_b + 1]; len_a + 1];
    for i in 1..=len_a {
        for j in 1..=len_b {
            let sub_sim = best_char_pair_similarity(&readings_a[i - 1], &readings_b[j - 1]);
            let diag = dp[i - 1][j - 1] + sub_sim;
            let skip_a = dp[i - 1][j];
            let skip_b = dp[i][j - 1];
            dp[i][j] = diag.max(skip_a).max(skip_b);
        }
    }

    let score = dp[len_a][len_b] / (len_a.max(len_b) as f64);
    score >= 0.55
}

fn char_pinyins(c: char) -> Vec<&'static str> {
    let mut utf8 = [0u8; 4];
    let slice: &str = c.encode_utf8(&mut utf8);
    let mut out = Vec::new();
    if let Some(multi) = slice.to_pinyin_multi().next().flatten() {
        for py in multi {
            let plain = py.plain();
            if !plain.is_empty() && !out.contains(&plain) {
                out.push(plain);
            }
        }
    }
    out
}

fn best_char_pair_similarity(py_a: &[&str], py_b: &[&str]) -> f64 {
    if py_a.is_empty() || py_b.is_empty() {
        return 0.0;
    }
    let mut best = 0.0_f64;
    for &pa in py_a {
        for &pb in py_b {
            let sim = pinyin_syllable_similarity(pa, pb);
            if sim > best {
                best = sim;
            }
            if best >= 0.999 {
                return 1.0;
            }
        }
    }
    best
}

fn split_pinyin(py: &str) -> (&str, &str) {
    for init in ["zh", "ch", "sh"] {
        if let Some(rest) = py.strip_prefix(init) {
            return (init, rest);
        }
    }
    if let Some(first) = py.as_bytes().first() {
        if matches!(
            first,
            b'b' | b'p'
                | b'm'
                | b'f'
                | b'd'
                | b't'
                | b'n'
                | b'l'
                | b'g'
                | b'k'
                | b'h'
                | b'j'
                | b'q'
                | b'x'
                | b'r'
                | b'z'
                | b'c'
                | b's'
                | b'y'
                | b'w'
        ) {
            return (&py[..1], &py[1..]);
        }
    }
    ("", py)
}

fn normalize_fuzzy_initial(init: &str) -> &str {
    match init {
        "zh" | "z" => "z",
        "ch" | "c" => "c",
        "sh" | "s" => "s",
        "n" | "l" | "r" => "l",
        "f" | "h" => "h",
        other => other,
    }
}

fn normalize_fuzzy_final(fin: &str) -> String {
    // Handle Mandarin front/back nasal and common vowel confusions.
    let s = match fin {
        "ang" => "an",
        "eng" => "en",
        "ing" => "in",
        "iang" => "ian",
        "uang" => "uan",
        "iong" => "ion",
        "ong" => "on",
        "uo" | "ou" => "o",
        "ui" | "uei" => "ei",
        "ve" | "ue" => "ue",
        "un" | "uen" => "un",
        "iu" | "iou" => "iu",
        other => other,
    };
    s.to_string()
}

fn fuzzy_initial_similarity(i1: &str, i2: &str) -> f64 {
    let a = normalize_fuzzy_initial(i1);
    let b = normalize_fuzzy_initial(i2);
    if a == b {
        return 1.0;
    }
    let pair = if a < b { (a, b) } else { (b, a) };
    match pair {
        ("b", "p") | ("d", "t") | ("g", "k") => 0.80,
        ("j", "q") | ("c", "z") => 0.75,
        ("s", "x") | ("q", "x") | ("j", "x") | ("c", "s") | ("s", "z") => 0.55,
        ("", "w") | ("", "y") => 0.50,
        ("b", "m") | ("l", "w") => 0.35,
        ("b", "g") | ("d", "g") | ("h", "k") => 0.25,
        _ => 0.0,
    }
}

fn pinyin_syllable_similarity(p1: &str, p2: &str) -> f64 {
    if p1 == p2 {
        return 1.0;
    }
    let (i1, f1_raw) = split_pinyin(p1);
    let (i2, f2_raw) = split_pinyin(p2);

    // Normalize zero-initial y/w glide orthography (yi->i, wu->u, yu->v).
    let (i1, f1_raw) = match (i1, f1_raw) {
        ("y", "i") => ("", "i"),
        ("w", "u") => ("", "u"),
        ("y", "u") => ("", "v"),
        pair => pair,
    };
    let (i2, f2_raw) = match (i2, f2_raw) {
        ("y", "i") => ("", "i"),
        ("w", "u") => ("", "u"),
        ("y", "u") => ("", "v"),
        pair => pair,
    };

    let f1 = normalize_fuzzy_final(f1_raw);
    let f2 = normalize_fuzzy_final(f2_raw);

    let init_s = fuzzy_initial_similarity(i1, i2);
    let fin_s = if f1 == f2 {
        1.0
    } else {
        normalized_levenshtein(&f1, &f2)
    };

    let structured = 0.35 * init_s + 0.65 * fin_s;
    let fuzzy_full_1 = format!("{}{}", normalize_fuzzy_initial(i1), f1);
    let fuzzy_full_2 = format!("{}{}", normalize_fuzzy_initial(i2), f2);
    if fuzzy_full_1 == fuzzy_full_2 {
        return 1.0;
    }
    structured.max(normalized_levenshtein(&fuzzy_full_1, &fuzzy_full_2) * 0.90)
}

// ---------------------------------------------------------------------------
// Case 2: Pure ASCII ↔ Pure ASCII
// ---------------------------------------------------------------------------

fn is_ascii_phonetically_similar(a: &str, b: &str) -> bool {
    let norm_a = normalize_ascii_token(a);
    let norm_b = normalize_ascii_token(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    // Case-only or spacing/hyphen-only normalization (e.g. "A G I" -> "AGI", "tauri" -> "Tauri").
    if norm_a == norm_b {
        return true;
    }
    if normalized_levenshtein(&norm_a, &norm_b) >= 0.45 {
        return true;
    }
    let skel_a = ascii_phonetic_skeleton(&norm_a);
    let skel_b = ascii_phonetic_skeleton(&norm_b);
    if skel_a == skel_b && !skel_a.is_empty() {
        return true;
    }
    normalized_levenshtein(&skel_a, &skel_b) >= 0.50
}

fn normalize_ascii_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn ascii_phonetic_skeleton(s: &str) -> String {
    let mut work = s.to_ascii_lowercase();
    if work.len() > 2 && work.ends_with('e') {
        work.pop();
    }
    for (pat, rep) in [
        ("ph", "f"),
        ("ck", "k"),
        ("qu", "kw"),
        ("zh", "s"),
        ("sh", "s"),
        ("ch", "s"),
        ("th", "t"),
        ("au", "o"),
        ("aw", "o"),
        ("ou", "o"),
        ("ow", "o"),
        ("oo", "o"),
        ("ee", "i"),
        ("ea", "i"),
        ("ie", "i"),
        ("ei", "i"),
        ("ai", "e"),
        ("ay", "e"),
    ] {
        work = work.replace(pat, rep);
    }

    let bytes = work.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    for (idx, &b) in bytes.iter().enumerate() {
        let mapped = match b {
            b'c' => {
                let next = bytes.get(idx + 1).copied().unwrap_or(0);
                if matches!(next, b'e' | b'i' | b'y') {
                    's'
                } else {
                    'k'
                }
            }
            b'y' => 'i',
            b'p' => 'b',
            b't' => 'd',
            b'k' => 'g',
            b'v' => 'f',
            b'z' => 's',
            _ => b as char,
        };
        if !out.ends_with(mapped) {
            out.push(mapped);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Case 3: Cross-Lingual CJK ↔ ASCII / Mixed
// ---------------------------------------------------------------------------

fn is_cross_lingual_phonetically_similar(a: &str, b: &str) -> bool {
    // 1. Handle pure-ASCII ↔ mixed-ASCII+CJK (e.g., `gate → git仓库`) when the embedded ASCII
    //    head/token phonetically matches the pure-ASCII side.
    let a_has_cjk = a.chars().any(is_cjk);
    let b_has_cjk = b.chars().any(is_cjk);
    if !a_has_cjk && b_has_cjk {
        if has_matching_ascii_segment(a, b) {
            return true;
        }
    } else if a_has_cjk && !b_has_cjk && has_matching_ascii_segment(b, a) {
        return true;
    }

    // 2. Transliterate CJK chars into plain pinyin (considering polyphones up to small cap)
    //    and compare folded cross-lingual phonetic forms.
    let forms_a = to_cross_lingual_forms(a);
    let forms_b = to_cross_lingual_forms(b);
    let mut best = 0.0_f64;
    for fa in &forms_a {
        for fb in &forms_b {
            if fa.is_empty() || fb.is_empty() {
                continue;
            }
            let sim = normalized_levenshtein(fa, fb);
            if sim > best {
                best = sim;
            }
            if best >= 0.48 {
                return true;
            }
        }
    }
    false
}

fn has_matching_ascii_segment(pure_ascii: &str, mixed: &str) -> bool {
    let target = normalize_ascii_token(pure_ascii);
    if target.len() < 2 {
        return false;
    }
    let mut seg = String::new();
    for ch in mixed.chars() {
        if ch.is_ascii_alphanumeric() {
            seg.push(ch);
        } else if seg.len() >= 2 {
            if is_ascii_phonetically_similar(&target, &seg) {
                return true;
            }
            seg.clear();
        } else {
            seg.clear();
        }
    }
    seg.len() >= 2 && is_ascii_phonetically_similar(&target, &seg)
}

fn to_cross_lingual_forms(s: &str) -> Vec<String> {
    // Expand up to 8 polyphone combinations cleanly (prevents combinatorial blowup on long strings).
    let mut raw_variants: Vec<String> = vec![String::new()];
    for ch in s.chars() {
        if is_cjk(ch) {
            let mut readings = char_pinyins(ch);
            if readings.is_empty() {
                continue;
            }
            if readings.len() > 2 || raw_variants.len() >= 8 {
                readings.truncate(1);
            }
            let mut next_variants = Vec::with_capacity(raw_variants.len() * readings.len());
            for base in &raw_variants {
                for &py in &readings {
                    let mut combined = base.clone();
                    combined.push_str(py);
                    next_variants.push(combined);
                }
            }
            raw_variants = next_variants;
        } else if ch.is_ascii_alphanumeric() {
            let lower = ch.to_ascii_lowercase();
            for v in &mut raw_variants {
                v.push(lower);
            }
        }
    }

    let mut folded = Vec::with_capacity(raw_variants.len());
    for raw in raw_variants {
        let f = fold_cross_lingual(&raw);
        if !folded.contains(&f) {
            folded.push(f);
        }
    }
    folded
}

/// Folds CJK-English ASR transliteration equivalences:
/// `l/r`, `b/p`, `d/t`, `g/k/c/q`, `s/z/c/sh/zh/ch`, `ao/au/ou/uo/o/u`, `ai/ay`, `i/y/e`.
fn fold_cross_lingual(s: &str) -> String {
    let mut work = s.to_ascii_lowercase();
    if work.len() > 2 && work.ends_with('e') {
        work.pop();
    }
    for (pat, rep) in [
        ("zh", "s"),
        ("ch", "s"),
        ("sh", "s"),
        ("th", "d"),
        ("ph", "f"),
        ("ck", "g"),
        ("ao", "u"),
        ("au", "u"),
        ("ou", "u"),
        ("uo", "u"),
        ("ow", "u"),
        ("oo", "u"),
        ("ai", "a"),
        ("ay", "a"),
        ("ee", "i"),
        ("ea", "i"),
        ("ie", "i"),
        ("ei", "i"),
    ] {
        work = work.replace(pat, rep);
    }

    let mut out = String::with_capacity(work.len());
    for ch in work.chars() {
        let mapped = match ch {
            'r' => 'l',
            'p' => 'b',
            't' => 'd',
            'k' | 'c' | 'q' => 'g',
            'z' => 's',
            'o' | 'w' | 'v' => 'u',
            'y' | 'e' => 'i',
            'h' => continue, // drop aspiration / silent h
            other => other,
        };
        if !out.ends_with(mapped) {
            out.push(mapped);
        }
    }
    out
}

fn normalized_levenshtein(a: &str, b: &str) -> f64 {
    let va: Vec<char> = a.chars().collect();
    let vb: Vec<char> = b.chars().collect();
    let la = va.len();
    let lb = vb.len();
    if la == 0 && lb == 0 {
        return 1.0;
    }
    if la == 0 || lb == 0 {
        return 0.0;
    }

    let mut prev: Vec<usize> = (0..=lb).collect();
    let mut curr = vec![0usize; lb + 1];
    for i in 1..=la {
        curr[0] = i;
        for j in 1..=lb {
            let cost = usize::from(va[i - 1] != vb[j - 1]);
            curr[j] = (prev[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    let dist = prev[lb];
    1.0 - (dist as f64 / la.max(lb) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_phonetic_gate_accepts_homophones_and_rejects_unrelated_synonyms() {
        let must_pass = [
            ("贵斯", "贵司"),
            ("部属", "部署"),
            ("不算", "估算"),
            ("蓉蓉", "荣龙"),
            ("哈希充突", "哈希冲突"),
            ("绘画", "会话"),
            ("寻呼", "巡湖"),
            ("复原教室", "多源教师"),
            ("编译器", "变译器"),
        ];
        for (wrong, correct) in must_pass {
            assert!(
                is_phonetically_plausible_correction(wrong, correct),
                "Expected CJK pair ({wrong} -> {correct}) to PASS phonetic gate"
            );
        }

        let must_reject = [
            ("方案", "计划"),
            ("删除", "去掉"),
            ("电脑", "手机"),
            ("普罗米修斯", "阿波罗"),
            ("这个示例", "形式"),
            ("苹果模型", "手机模型"),
            ("渲染引擎", "图形渲染引擎"),
            ("表就做", "回应表就做"),
            ("旧引擎", "引擎"),
        ];
        for (wrong, correct) in must_reject {
            assert!(
                !is_phonetically_plausible_correction(wrong, correct),
                "Expected CJK pair ({wrong} -> {correct}) to REJECT phonetic gate"
            );
        }
    }

    #[test]
    fn ascii_phonetic_gate_accepts_similar_terms_and_rejects_unrelated_swaps() {
        let must_pass = [
            ("ESR", "ASR"),
            ("slope", "slop"),
            ("cloud", "Claude"),
            ("Tory", "Tauri"),
            ("gate", "git"),
            ("A G I", "AGI"),
            ("tauri", "Tauri"),
        ];
        for (wrong, correct) in must_pass {
            assert!(
                is_phonetically_plausible_correction(wrong, correct),
                "Expected ASCII pair ({wrong} -> {correct}) to PASS phonetic gate"
            );
        }

        let must_reject = [
            ("foo", "bar"),
            ("react", "vue"),
            ("G O", "Drill"),
        ];
        for (wrong, correct) in must_reject {
            assert!(
                !is_phonetically_plausible_correction(wrong, correct),
                "Expected ASCII pair ({wrong} -> {correct}) to REJECT phonetic gate"
            );
        }
    }

    #[test]
    fn mixed_cross_lingual_phonetic_gate_accepts_transliterations_and_rejects_unrelated() {
        let must_pass = [
            ("逃离", "Tauri"),
            ("死板", "spine"),
            ("组做", "todo"),
            ("摆", "ban"),
            ("题", "Tier"),
            ("gate", "git仓库"),
        ];
        for (wrong, correct) in must_pass {
            assert!(
                is_phonetically_plausible_correction(wrong, correct),
                "Expected mixed pair ({wrong} -> {correct}) to PASS phonetic gate"
            );
        }

        let must_reject = [
            ("他", "pi"),
            ("我们", "React"),
            ("苹果", "Docker"),
            ("React框架", "Vue框架"),
            ("调度策略", "调度策略v2"),
        ];
        for (wrong, correct) in must_reject {
            assert!(
                !is_phonetically_plausible_correction(wrong, correct),
                "Expected mixed pair ({wrong} -> {correct}) to REJECT phonetic gate"
            );
        }
    }
}
