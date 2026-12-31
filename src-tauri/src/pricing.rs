use crate::models::{AsrUsage, LlmUsage, QWEN4_ASR, QWEN4_ASR_STREAMING};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, TimeZone, Timelike, Utc, Weekday};
use serde::{Deserialize, Serialize};

/// Monotonically increasing version of the built-in official pricing ledger.
/// Incrementing this triggers automatic historical cost recalculation from
/// `history.jsonl` + `learning_usage.jsonl` on startup.
pub const PRICING_LEDGER_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum AsrRate {
    Duration { cny_per_hour: f64, cny_per_second: f64 },
    Tokens { input_per_1m_cny: f64, output_per_1m_cny: f64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AsrPriceRule {
    pub model: String,
    pub provider_label: String,
    /// RFC 3339 inclusive start timestamp.
    pub effective_from: String,
    /// Optional RFC 3339 exclusive end timestamp (`None` = currently active).
    pub effective_until: Option<String>,
    #[serde(flatten)]
    pub rate: AsrRate,
    pub promo_note: Option<String>,
    pub source_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LlmPriceRule {
    pub model: String,
    pub provider_label: String,
    /// RFC 3339 inclusive start timestamp.
    pub effective_from: String,
    /// Optional RFC 3339 exclusive end timestamp (`None` = currently active).
    pub effective_until: Option<String>,
    /// Peak CNY per 1M cache-miss input tokens.
    pub input_per_1m_cny: f64,
    /// Peak CNY per 1M cache-hit input tokens.
    pub cached_per_1m_cny: f64,
    /// Peak CNY per 1M output tokens.
    pub output_per_1m_cny: f64,
    /// Optional off-peak multiplier (e.g. `Some(0.5)` for DeepSeek 50% off-peak discount).
    pub off_peak_ratio: Option<f64>,
    pub off_peak_rule_note: Option<String>,
    pub source_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PricingLedgerSnapshot {
    pub ledger_version: u32,
    pub current_beijing_time: String,
    pub current_beijing_off_peak: bool,
    pub current_period_label: String,
    pub asr_rules: Vec<AsrPriceRule>,
    pub llm_rules: Vec<LlmPriceRule>,
}

const DEEPSEEK_PEAK_RULE_NOTE: &str =
    "北京时间工作日 09:00–12:00、14:00–18:00 正常价，其余时段与周末 5 折";

pub fn default_asr_rules() -> Vec<AsrPriceRule> {
    let qwen_audio = |model: &str, input_per_1m_cny, output_per_1m_cny| AsrPriceRule {
        model: model.to_string(),
        provider_label: "阿里云百炼".to_string(),
        effective_from: "2026-12-30T00:00:00+08:00".to_string(),
        effective_until: None,
        rate: AsrRate::Tokens { input_per_1m_cny, output_per_1m_cny },
        promo_note: None,
        source_note: "help.aliyun.com 华北2(北京)".to_string(),
    };
    vec![
        AsrPriceRule {
            model: QWEN4_ASR_STREAMING.to_string(),
            provider_label: "阿里云百炼".to_string(),
            effective_from: "2026-12-30T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 0.9, cny_per_second: 0.00025 },
            promo_note: Some("计至最后一个有效句尾，不含末尾静音".to_string()),
            source_note: "help.aliyun.com 华北2(北京)".to_string(),
        },
        AsrPriceRule {
            model: QWEN4_ASR.to_string(),
            provider_label: "阿里云百炼".to_string(),
            effective_from: "2026-12-30T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 0.72, cny_per_second: 0.0002 },
            promo_note: Some("整段音频，含静音".to_string()),
            source_note: "help.aliyun.com 华北2(北京)".to_string(),
        },
        qwen_audio("qwen-audio-3.1-asr-flash-message", 6.0, 4.5),
        qwen_audio("qwen-audio-3.1-asr-flash-streaming", 6.0, 4.5),
        qwen_audio("qwen-audio-3.1-asr-flash", 0.8, 2.7),
        AsrPriceRule {
            model: "qwen3-asr-flash-realtime".to_string(),
            provider_label: "阿里云百炼".to_string(),
            effective_from: "2025-01-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 1.188, cny_per_second: 0.00033 },
            promo_note: Some("按输入音频时长计费（¥0.00033/秒）".to_string()),
            source_note: "help.aliyun.com 华北2(北京)".to_string(),
        },
        AsrPriceRule {
            model: "fun-asr-realtime".to_string(),
            provider_label: "阿里云百炼".to_string(),
            effective_from: "2025-01-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 1.188, cny_per_second: 0.00033 },
            promo_note: Some("按输入音频时长计费（¥0.00033/秒）".to_string()),
            source_note: "help.aliyun.com 华北2(北京)".to_string(),
        },
        AsrPriceRule {
            model: "qwen3-asr-flash".to_string(),
            provider_label: "阿里云百炼".to_string(),
            effective_from: "2025-01-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 0.792, cny_per_second: 0.00022 },
            promo_note: Some("批式识别，按音频时长计费（¥0.00022/秒）".to_string()),
            source_note: "help.aliyun.com 华北2(北京)".to_string(),
        },
        AsrPriceRule {
            model: "deepseek-asr".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2026-11-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 0.39, cny_per_second: 0.39 / 3600.0 },
            promo_note: Some("上线限时 5 折（刊例原价 ¥0.78/小时）".to_string()),
            source_note: "api-docs.deepseek.com".to_string(),
        },
        AsrPriceRule {
            model: "whisper-1".to_string(),
            provider_label: "OpenAI 兼容".to_string(),
            effective_from: "2025-01-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 2.61, cny_per_second: 2.61 / 3600.0 },
            promo_note: Some("$0.006/分钟 折算参考".to_string()),
            source_note: "openai.com/api/pricing".to_string(),
        },
    ]
}

pub fn default_llm_rules() -> Vec<LlmPriceRule> {
    vec![
        LlmPriceRule {
            model: "deepseek-flash".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2026-08-17T00:00:00+08:00".to_string(),
            effective_until: None,
            input_per_1m_cny: 2.00,
            cached_per_1m_cny: 0.04,
            output_per_1m_cny: 8.00,
            off_peak_ratio: Some(0.5),
            off_peak_rule_note: Some(DEEPSEEK_PEAK_RULE_NOTE.to_string()),
            source_note: "api-docs.deepseek.com".to_string(),
        },
        LlmPriceRule {
            model: "deepseek-v4-flash".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2026-08-17T00:00:00+08:00".to_string(),
            effective_until: None,
            input_per_1m_cny: 2.00,
            cached_per_1m_cny: 0.04,
            output_per_1m_cny: 8.00,
            off_peak_ratio: Some(0.5),
            off_peak_rule_note: Some(DEEPSEEK_PEAK_RULE_NOTE.to_string()),
            source_note: "api-docs.deepseek.com".to_string(),
        },
        LlmPriceRule {
            model: "deepseek-chat".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2026-08-17T00:00:00+08:00".to_string(),
            effective_until: None,
            input_per_1m_cny: 2.00,
            cached_per_1m_cny: 0.04,
            output_per_1m_cny: 8.00,
            off_peak_ratio: Some(0.5),
            off_peak_rule_note: Some(DEEPSEEK_PEAK_RULE_NOTE.to_string()),
            source_note: "api-docs.deepseek.com".to_string(),
        },
        LlmPriceRule {
            model: "deepseek-v4-pro".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2026-08-17T00:00:00+08:00".to_string(),
            effective_until: None,
            input_per_1m_cny: 9.00,
            cached_per_1m_cny: 0.30,
            output_per_1m_cny: 27.00,
            off_peak_ratio: Some(0.5),
            off_peak_rule_note: Some(DEEPSEEK_PEAK_RULE_NOTE.to_string()),
            source_note: "api-docs.deepseek.com".to_string(),
        },
    ]
}

fn beijing_offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("valid UTC+8 offset")
}

fn parse_ts_utc(ts: &str) -> DateTime<Utc> {
    let trimmed = ts.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return dt.with_timezone(&Utc);
    }
    if trimmed.len() >= 10 {
        if let Ok(date) = NaiveDate::parse_from_str(&trimmed[..10], "%Y-%m-%d") {
            if let Some(naive_dt) = date.and_hms_opt(12, 0, 0) {
                if let Some(local_bj) = beijing_offset().from_local_datetime(&naive_dt).single() {
                    return local_bj.with_timezone(&Utc);
                }
            }
        }
    }
    Utc::now()
}

/// Evaluates DeepSeek's official Beijing Time (UTC+8) peak/off-peak schedule:
/// - Peak (1.0x): Mon–Fri `09:00–12:00` and `14:00–18:00` Beijing Time.
/// - Off-peak (0.5x): All other weekday hours + all day Saturday & Sunday.
pub fn is_deepseek_off_peak_beijing(ts: &str) -> bool {
    is_deepseek_off_peak_dt(parse_ts_utc(ts))
}

pub fn is_deepseek_off_peak_dt(dt_utc: DateTime<Utc>) -> bool {
    let bj = dt_utc.with_timezone(&beijing_offset());
    if matches!(bj.weekday(), Weekday::Sat | Weekday::Sun) {
        return true;
    }
    let hour = bj.hour();
    let is_peak = (9..12).contains(&hour) || (14..18).contains(&hour);
    !is_peak
}

fn select_asr_rule<'a>(rules: &'a [AsrPriceRule], model: &str, at: DateTime<Utc>) -> Option<&'a AsrPriceRule> {
    let target = model.trim().to_ascii_lowercase();
    let matching: Vec<&AsrPriceRule> = rules
        .iter()
        .filter(|r| r.model.eq_ignore_ascii_case(&target))
        .collect();
    if matching.is_empty() {
        return None;
    }

    // Prefer the most recent effective range covering `at`.
    let active = matching
        .iter()
        .copied()
        .filter(|r| {
            let from = parse_ts_utc(&r.effective_from);
            let until_ok = r
                .effective_until
                .as_deref()
                .map(|u| at < parse_ts_utc(u))
                .unwrap_or(true);
            at >= from && until_ok
        })
        .max_by_key(|r| parse_ts_utc(&r.effective_from));

    if active.is_some() {
        return active;
    }

    // Fallback to earliest rule if `at` predates the first recorded range.
    matching
        .into_iter()
        .min_by_key(|r| parse_ts_utc(&r.effective_from))
}

fn select_llm_rule<'a>(rules: &'a [LlmPriceRule], model: &str, at: DateTime<Utc>) -> Option<&'a LlmPriceRule> {
    let target = model.trim().to_ascii_lowercase();
    let matching: Vec<&LlmPriceRule> = rules
        .iter()
        .filter(|r| r.model.eq_ignore_ascii_case(&target))
        .collect();
    if matching.is_empty() {
        return None;
    }

    let active = matching
        .iter()
        .copied()
        .filter(|r| {
            let from = parse_ts_utc(&r.effective_from);
            let until_ok = r
                .effective_until
                .as_deref()
                .map(|u| at < parse_ts_utc(u))
                .unwrap_or(true);
            at >= from && until_ok
        })
        .max_by_key(|r| parse_ts_utc(&r.effective_from));

    if active.is_some() {
        return active;
    }

    matching
        .into_iter()
        .min_by_key(|r| parse_ts_utc(&r.effective_from))
}

/// None means the service did not report the usage required by this model.
pub fn resolve_asr_cost_cny(
    model: &str, duration_ms: u64, ts: &str, usage: Option<&AsrUsage>,
) -> Option<f64> {
    resolve_asr_cost_cny_with_rules(&default_asr_rules(), model, duration_ms, ts, usage)
}

pub fn resolve_asr_cost_cny_with_rules(
    rules: &[AsrPriceRule],
    model: &str,
    duration_ms: u64,
    ts: &str,
    usage: Option<&AsrUsage>,
) -> Option<f64> {
    let Some(rule) = select_asr_rule(rules, model, parse_ts_utc(ts)) else {
        return Some(0.0);
    };
    match rule.rate {
        AsrRate::Duration { cny_per_second, .. }
            if matches!(rule.model.as_str(), QWEN4_ASR_STREAMING | QWEN4_ASR) =>
        {
            let AsrUsage::Seconds { billed_seconds } = usage? else { return None };
            Some(*billed_seconds as f64 * cny_per_second)
        }
        AsrRate::Duration { cny_per_hour, .. } => Some(cny_per_hour * duration_ms as f64 / 3_600_000.0),
        AsrRate::Tokens { input_per_1m_cny, output_per_1m_cny } => {
            let AsrUsage::Tokens { input_tokens, output_tokens } = usage? else { return None };
            Some((*input_tokens as f64 * input_per_1m_cny
                + *output_tokens as f64 * output_per_1m_cny) / 1_000_000.0)
        }
    }
}

/// Resolves LLM token cost in CNY for `(model, usage, timestamp)` including Beijing peak/off-peak discounts.
pub fn resolve_llm_cost_cny(model: &str, usage: &LlmUsage, ts: &str) -> f64 {
    let rules = default_llm_rules();
    resolve_llm_cost_cny_with_rules(&rules, model, usage, ts)
}

pub fn resolve_llm_cost_cny_with_rules(
    rules: &[LlmPriceRule],
    model: &str,
    usage: &LlmUsage,
    ts: &str,
) -> f64 {
    let at = parse_ts_utc(ts);
    let Some(rule) = select_llm_rule(rules, model, at) else {
        return 0.0;
    };
    let uncached_input = usage.input.saturating_sub(usage.cached);
    let total_output = usage.output.saturating_add(usage.reasoning);
    let multiplier = match rule.off_peak_ratio {
        Some(ratio) if is_deepseek_off_peak_dt(at) => ratio,
        _ => 1.0,
    };

    ((uncached_input as f64 * rule.input_per_1m_cny)
        + (usage.cached as f64 * rule.cached_per_1m_cny)
        + (total_output as f64 * rule.output_per_1m_cny))
        * multiplier
        / 1_000_000.0
}

/// Returns a serializable snapshot of the official pricing ledger and live Beijing peak/off-peak status.
pub fn get_pricing_ledger_snapshot() -> PricingLedgerSnapshot {
    let now_utc = Utc::now();
    let bj = now_utc.with_timezone(&beijing_offset());
    let off_peak = is_deepseek_off_peak_dt(now_utc);
    let period_label = if off_peak {
        "当前低谷 5 折时段（北京时间）".to_string()
    } else {
        "当前高峰正常价时段（北京时间）".to_string()
    };

    PricingLedgerSnapshot {
        ledger_version: PRICING_LEDGER_VERSION,
        current_beijing_time: bj.format("%Y-%m-%d %H:%M UTC+8").to_string(),
        current_beijing_off_peak: off_peak,
        current_period_label: period_label,
        asr_rules: default_asr_rules(),
        llm_rules: default_llm_rules(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deepseek_beijing_peak_and_off_peak_schedule() {
        // 2026-12-15 is Tuesday
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T09:00:00+08:00")); // Peak start
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T10:30:00+08:00")); // Morning peak
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T11:59:59+08:00")); // Morning peak end
        assert!(is_deepseek_off_peak_beijing("2026-12-15T12:00:00+08:00")); // Lunch off-peak
        assert!(is_deepseek_off_peak_beijing("2026-12-15T12:30:00+08:00")); // Lunch off-peak
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T14:00:00+08:00")); // Afternoon peak start
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T15:15:00+08:00")); // Afternoon peak
        assert!(is_deepseek_off_peak_beijing("2026-12-15T18:00:00+08:00")); // Evening off-peak
        assert!(is_deepseek_off_peak_beijing("2026-12-15T20:00:00+08:00")); // Evening off-peak
        assert!(is_deepseek_off_peak_beijing("2026-12-15T08:30:00+08:00")); // Early morning off-peak

        // UTC timestamps converted to UTC+8: 02:30Z = 10:30+08 (Tue peak); 04:30Z = 12:30+08 (Tue off-peak)
        assert!(!is_deepseek_off_peak_beijing("2026-12-15T02:30:00Z"));
        assert!(is_deepseek_off_peak_beijing("2026-12-15T04:30:00Z"));

        // Weekends (2026-12-19 Saturday, 2026-12-20 Sunday): all day off-peak!
        assert!(is_deepseek_off_peak_beijing("2026-12-19T10:00:00+08:00"));
        assert!(is_deepseek_off_peak_beijing("2026-12-20T15:00:00+08:00"));
    }

    #[test]
    fn asr_and_llm_costs_respect_timestamps_and_peak_off_peak() {
        // 1 hour of qwen3-asr-flash-realtime = ¥1.188
        let qwen_rt = resolve_asr_cost_cny("qwen3-asr-flash-realtime", 3_600_000, "2026-12-15T10:00:00+08:00", None).unwrap();
        assert!((qwen_rt - 1.188).abs() < 1e-9);

        // 1 hour of qwen3-asr-flash = ¥0.792
        let qwen_batch = resolve_asr_cost_cny("qwen3-asr-flash", 3_600_000, "2026-12-15T10:00:00+08:00", None).unwrap();
        assert!((qwen_batch - 0.792).abs() < 1e-9);

        // 1 hour of deepseek-asr = ¥0.39 (50% launch promo)
        let ds_asr = resolve_asr_cost_cny("deepseek-asr", 3_600_000, "2026-12-15T10:00:00+08:00", None).unwrap();
        assert!((ds_asr - 0.39).abs() < 1e-9);

        // LLM: 1M uncached input + 1M cached input + 1M output on deepseek-flash
        let usage = LlmUsage {
            input: 2_000_000,
            cached: 1_000_000,
            output: 1_000_000,
            reasoning: 0,
        };
        // Peak (Tue 10:00+08): 2.00 + 0.04 + 8.00 = 10.04
        let peak_cost = resolve_llm_cost_cny("deepseek-flash", &usage, "2026-12-15T10:00:00+08:00");
        assert!((peak_cost - 10.04).abs() < 1e-9);
        // Off-peak (Tue 20:00+08): 50% = 5.02
        let off_peak_cost = resolve_llm_cost_cny("deepseek-flash", &usage, "2026-12-15T20:00:00+08:00");
        assert!((off_peak_cost - 5.02).abs() < 1e-9);
    }

    #[test]
    fn time_versioned_asr_rules_pick_exact_historical_window() {
        let mut rules = default_asr_rules();
        // Simulate future end of DeepSeek ASR 50% promo on 2027-01-01
        if let Some(ds) = rules.iter_mut().find(|r| r.model == "deepseek-asr") {
            ds.effective_until = Some("2027-01-01T00:00:00+08:00".to_string());
        }
        rules.push(AsrPriceRule {
            model: "deepseek-asr".to_string(),
            provider_label: "DeepSeek".to_string(),
            effective_from: "2027-01-01T00:00:00+08:00".to_string(),
            effective_until: None,
            rate: AsrRate::Duration { cny_per_hour: 0.78, cny_per_second: 0.78 / 3600.0 },
            promo_note: None,
            source_note: "api-docs.deepseek.com".to_string(),
        });

        let promo = resolve_asr_cost_cny_with_rules(&rules, "deepseek-asr", 3_600_000, "2026-12-15T10:00:00+08:00", None).unwrap();
        let list_price = resolve_asr_cost_cny_with_rules(&rules, "deepseek-asr", 3_600_000, "2027-01-02T10:00:00+08:00", None).unwrap();
        assert!((promo - 0.39).abs() < 1e-9);
        assert!((list_price - 0.78).abs() < 1e-9);
    }
}
