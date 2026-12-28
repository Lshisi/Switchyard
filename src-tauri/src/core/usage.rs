use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Duration, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::adapters::antigravity::credential::default_gemini_dir;
use crate::adapters::codex::auth_store::default_codex_home;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsagePlatform {
    Codex,
    Antigravity,
}

#[derive(Debug, Clone)]
struct UsageEvent {
    ts_secs: i64,
    day_key: String, // Local YYYY-MM-DD
    platform: UsagePlatform,
    source_key: String, // e.g. "official", "relaya", "deepseek", "gemini", "claude"
    model: String,
    uncached_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
}

#[derive(Debug, Clone)]
struct CachedFileEntry {
    mtime_secs: u64,
    file_len: u64,
    events: Vec<UsageEvent>,
}

/// Thread-safe per-file mtime+size cache so historical session logs are only parsed once.
#[derive(Default)]
pub struct UsageScannerCache {
    files: Mutex<HashMap<PathBuf, CachedFileEntry>>,
}

#[derive(Debug, Clone, Copy)]
struct ModelPricingUsdPerM {
    input: f64,
    cache_read: f64,
    cache_write: f64,
    output: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub requests: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePlatformBreakdown {
    pub platform: UsagePlatform,
    pub label: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelBreakdown {
    pub platform: UsagePlatform,
    pub source_label: String,
    pub model: String,
    pub requests: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDailyPoint {
    pub day: String, // YYYY-MM-DD
    pub requests: u64,
    pub total_tokens: u64,
    pub codex_tokens: u64,
    pub antigravity_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummaryPayload {
    pub range: String,
    pub platform_filter: String,
    pub totals: UsageTotals,
    pub platforms: Vec<UsagePlatformBreakdown>,
    pub models: Vec<UsageModelBreakdown>,
    pub daily: Vec<UsageDailyPoint>,
    pub scanned_files: usize,
    pub updated_at: String,
}

fn lookup_model_pricing(model: &str) -> ModelPricingUsdPerM {
    let m = model.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(m.as_str());

    if base.contains("claude-opus") || base.contains("opus") {
        ModelPricingUsdPerM {
            input: 15.0,
            cache_read: 1.5,
            cache_write: 18.75,
            output: 75.0,
        }
    } else if base.contains("claude-sonnet") || base.contains("sonnet") {
        ModelPricingUsdPerM {
            input: 3.0,
            cache_read: 0.30,
            cache_write: 3.75,
            output: 15.0,
        }
    } else if base.contains("claude-haiku") || base.contains("haiku") {
        ModelPricingUsdPerM {
            input: 0.80,
            cache_read: 0.08,
            cache_write: 1.0,
            output: 4.0,
        }
    } else if base.contains("deepseek-v4")
        || base.contains("deepseek-r1")
        || base.contains("deepseek-reasoner")
    {
        ModelPricingUsdPerM {
            input: 0.55,
            cache_read: 0.14,
            cache_write: 0.55,
            output: 2.19,
        }
    } else if base.contains("deepseek") {
        ModelPricingUsdPerM {
            input: 0.27,
            cache_read: 0.07,
            cache_write: 0.27,
            output: 1.10,
        }
    } else if base.contains("gemini")
        && (base.contains("hydrogen") || base.contains("helium") || base.contains("flash"))
    {
        ModelPricingUsdPerM {
            input: 0.30,
            cache_read: 0.075,
            cache_write: 0.30,
            output: 2.50,
        }
    } else if base.contains("gemini") {
        // Gemini Pro / Neon flagship reference rate
        ModelPricingUsdPerM {
            input: 1.25,
            cache_read: 0.31,
            cache_write: 1.25,
            output: 10.0,
        }
    } else if base.contains("mini") || base.contains("nano") {
        ModelPricingUsdPerM {
            input: 0.25,
            cache_read: 0.025,
            cache_write: 0.25,
            output: 2.0,
        }
    } else if base.starts_with("gpt-") || base.starts_with("o1") || base.starts_with("o3") || base.starts_with("o4") {
        // OpenAI Codex / GPT flagship reference rate
        ModelPricingUsdPerM {
            input: 2.0,
            cache_read: 0.20,
            cache_write: 2.0,
            output: 16.0,
        }
    } else {
        ModelPricingUsdPerM {
            input: 1.50,
            cache_read: 0.15,
            cache_write: 1.50,
            output: 6.0,
        }
    }
}

fn estimate_event_cost_usd(ev: &UsageEvent) -> f64 {
    let p = lookup_model_pricing(&ev.model);
    let m = 1_000_000.0;
    (ev.uncached_input as f64 / m) * p.input
        + (ev.cache_read as f64 / m) * p.cache_read
        + (ev.cache_write as f64 / m) * p.cache_write
        + (ev.output as f64 / m) * p.output
}

fn parse_timestamp_local(raw: &str) -> Option<(i64, String)> {
    let utc = DateTime::parse_from_rfc3339(raw)
        .ok()?
        .with_timezone(&Utc);
    let local = utc.with_timezone(&Local);
    Some((utc.timestamp(), local.format("%Y-%m-%d").to_string()))
}

fn collect_jsonl_files_recursive(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_jsonl_files_recursive(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
}

fn collect_antigravity_transcripts(gemini_dir: &Path, out: &mut Vec<PathBuf>) {
    let brain_dir = gemini_dir.join("antigravity").join("brain");
    let Ok(entries) = fs::read_dir(&brain_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        if p.is_file() {
            out.push(p);
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CodexTokenTuple {
    input: u64,
    cached_input: u64,
    cache_write: u64,
    output: u64,
    reasoning: u64,
    total: u64,
}

impl CodexTokenTuple {
    fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let input = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cached_input = obj
            .get("cached_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_write = obj
            .get("cache_write_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        let reasoning = obj
            .get("reasoning_output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = obj
            .get("total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(input.saturating_add(output));
        Some(Self {
            input,
            cached_input,
            cache_write,
            output,
            reasoning,
            total,
        })
    }

    fn delta_from(self, prev: Self) -> Option<Self> {
        if self == prev {
            return None;
        }
        if self.total < prev.total || self.input < prev.input || self.output < prev.output {
            return None;
        }
        Some(Self {
            input: self.input.saturating_sub(prev.input),
            cached_input: self.cached_input.saturating_sub(prev.cached_input),
            cache_write: self.cache_write.saturating_sub(prev.cache_write),
            output: self.output.saturating_sub(prev.output),
            reasoning: self.reasoning.saturating_sub(prev.reasoning),
            total: self.total.saturating_sub(prev.total),
        })
    }
}

fn parse_codex_session_file(path: &Path) -> Vec<UsageEvent> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut events = Vec::new();

    let mut session_provider = String::from("openai");
    let mut current_model = String::from("codex");
    let mut prev_total: Option<CodexTokenTuple> = None;

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("token_count")
            && !line.contains("session_meta")
            && !line.contains("turn_context")
        {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let top_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(payload) = obj.get("payload") else {
            continue;
        };

        if top_type == "session_meta" {
            if let Some(mp) = payload
                .get("model_provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                session_provider = mp.to_ascii_lowercase();
            }
            continue;
        }

        if let Some(m) = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            current_model = m.to_owned();
        }

        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(info) = payload.get("info").and_then(Value::as_object) else {
            continue;
        };

        let cur_tot = info
            .get("total_token_usage")
            .and_then(CodexTokenTuple::from_value);
        let cur_last = info
            .get("last_token_usage")
            .and_then(CodexTokenTuple::from_value);

        let delta = match (prev_total, cur_tot, cur_last) {
            (Some(prev), Some(tot), _) if prev == tot => continue, // duplicate snapshot
            (Some(prev), Some(tot), last) => {
                tot.delta_from(prev).or(last).unwrap_or_default()
            }
            (None, Some(tot), Some(last)) => {
                // On first event of a session, prefer last_token_usage if total equals last,
                // otherwise use total so resumed/truncated logs still count accurately.
                if tot.total == last.total {
                    last
                } else {
                    tot
                }
            }
            (None, Some(tot), None) => tot,
            (_, None, Some(last)) => last,
            (_, None, None) => continue,
        };

        if let Some(tot) = cur_tot {
            prev_total = Some(tot);
        }

        if delta.input == 0 && delta.output == 0 && delta.total == 0 {
            continue;
        }

        let Some(ts_str) = obj.get("timestamp").and_then(Value::as_str) else {
            continue;
        };
        let Some((ts_secs, day_key)) = parse_timestamp_local(ts_str) else {
            continue;
        };

        let (source_key, clean_model) = if let Some((prefix, rest)) = current_model.split_once('/')
        {
            (prefix.trim().to_ascii_lowercase(), rest.trim().to_owned())
        } else if session_provider.is_empty() || session_provider == "openai" {
            ("official".to_owned(), current_model.clone())
        } else {
            (session_provider.clone(), current_model.clone())
        };

        // In OpenAI/Codex usage, `cached_input_tokens` is a subset of `input_tokens`.
        let uncached_input = delta.input.saturating_sub(delta.cached_input);

        events.push(UsageEvent {
            ts_secs,
            day_key,
            platform: UsagePlatform::Codex,
            source_key,
            model: clean_model,
            uncached_input,
            cache_read: delta.cached_input,
            cache_write: delta.cache_write,
            output: delta.output,
            reasoning: delta.reasoning,
        });
    }

    events
}

fn parse_antigravity_transcript_file(path: &Path) -> Vec<UsageEvent> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut events = Vec::new();

    for line in reader.lines().map_while(Result::ok) {
        if !line.contains("PLANNER_RESPONSE") {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if obj.get("source").and_then(Value::as_str) != Some("MODEL") {
            continue;
        }
        let Some(model) = obj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let uncached_input = obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_read = obj
            .get("cache_read_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        if uncached_input == 0 && cache_read == 0 && output == 0 {
            continue;
        }
        let Some(ts_str) = obj.get("created_at").and_then(Value::as_str) else {
            continue;
        };
        let Some((ts_secs, day_key)) = parse_timestamp_local(ts_str) else {
            continue;
        };

        let lower_m = model.to_ascii_lowercase();
        let source_key = if lower_m.contains("claude") {
            "claude".to_owned()
        } else {
            "gemini".to_owned()
        };

        events.push(UsageEvent {
            ts_secs,
            day_key,
            platform: UsagePlatform::Antigravity,
            source_key,
            model: model.to_owned(),
            uncached_input,
            cache_read,
            cache_write: 0,
            output,
            reasoning: 0,
        });
    }

    events
}

fn load_cached_file_events(
    cache: &UsageScannerCache,
    path: &Path,
    platform: UsagePlatform,
) -> Vec<UsageEvent> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    let file_len = meta.len();
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Ok(guard) = cache.files.lock() {
        if let Some(hit) = guard.get(path) {
            if hit.file_len == file_len && hit.mtime_secs == mtime_secs {
                return hit.events.clone();
            }
        }
    }

    let parsed = match platform {
        UsagePlatform::Codex => parse_codex_session_file(path),
        UsagePlatform::Antigravity => parse_antigravity_transcript_file(path),
    };

    if let Ok(mut guard) = cache.files.lock() {
        guard.insert(
            path.to_path_buf(),
            CachedFileEntry {
                mtime_secs,
                file_len,
                events: parsed.clone(),
            },
        );
    }

    parsed
}

fn resolve_source_display_label(
    platform: UsagePlatform,
    source_key: &str,
    provider_names: &HashMap<String, String>,
) -> String {
    match platform {
        UsagePlatform::Antigravity => {
            if source_key == "claude" {
                "Claude".to_owned()
            } else {
                "Gemini".to_owned()
            }
        }
        UsagePlatform::Codex => {
            if source_key == "official" || source_key == "openai" {
                return "Codex 官方".to_owned();
            }
            if let Some(name) = provider_names.get(source_key) {
                return name.clone();
            }
            if crate::adapters::codex::gateway::is_switchyard_gateway_slug(source_key) {
                return "Switchyard".to_owned();
            }
            if source_key == "magpie" {
                return "Magpie".to_owned();
            }
            let mut chars = source_key.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "中转".to_owned(),
            }
        }
    }
}

fn cutoff_timestamp_for_range(range: &str, now_local: DateTime<Local>) -> Option<i64> {
    let today: NaiveDate = now_local.date_naive();
    let start_date = match range {
        "today" => today,
        "7d" => today - Duration::days(6),
        "30d" => today - Duration::days(29),
        _ => return None,
    };
    let naive_midnight = start_date.and_hms_opt(0, 0, 0)?;
    Local
        .from_local_datetime(&naive_midnight)
        .earliest()
        .or_else(|| Local.from_local_datetime(&naive_midnight).latest())
        .map(|dt| dt.with_timezone(&Utc).timestamp())
}

/// Scans local Codex session logs and Antigravity Desktop transcript logs (with mtime caching)
/// and returns aggregated token & reference API cost metrics for the requested range & platform.
pub fn compute_local_usage_summary(
    cache: &UsageScannerCache,
    range: &str,
    platform_filter: &str,
    provider_names: &HashMap<String, String>,
) -> UsageSummaryPayload {
    let norm_range = match range {
        "today" | "7d" | "30d" | "all" => range,
        _ => "7d",
    };
    let norm_platform = match platform_filter {
        "codex" | "antigravity" | "all" => platform_filter,
        _ => "all",
    };

    let codex_home = default_codex_home();
    let mut codex_files = Vec::new();
    collect_jsonl_files_recursive(&codex_home.join("sessions"), &mut codex_files);
    collect_jsonl_files_recursive(&codex_home.join("archived_sessions"), &mut codex_files);

    let mut agy_files = Vec::new();
    collect_antigravity_transcripts(&default_gemini_dir(), &mut agy_files);

    let scanned_files = codex_files.len() + agy_files.len();
    let now_local = Local::now();
    let cutoff_ts = cutoff_timestamp_for_range(norm_range, now_local);

    let mut all_events = Vec::new();
    if norm_platform != "antigravity" {
        for p in &codex_files {
            all_events.extend(load_cached_file_events(cache, p, UsagePlatform::Codex));
        }
    }
    if norm_platform != "codex" {
        for p in &agy_files {
            all_events.extend(load_cached_file_events(cache, p, UsagePlatform::Antigravity));
        }
    }

    aggregate_events(
        &all_events,
        norm_range,
        norm_platform,
        cutoff_ts,
        now_local,
        provider_names,
        scanned_files,
    )
}

fn aggregate_events(
    events: &[UsageEvent],
    range: &str,
    platform_filter: &str,
    cutoff_ts: Option<i64>,
    now_local: DateTime<Local>,
    provider_names: &HashMap<String, String>,
    scanned_files: usize,
) -> UsageSummaryPayload {
    let mut totals = UsageTotals::default();
    let mut codex_p = UsagePlatformBreakdown {
        platform: UsagePlatform::Codex,
        label: "Codex".to_owned(),
        requests: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
    };
    let mut agy_p = UsagePlatformBreakdown {
        platform: UsagePlatform::Antigravity,
        label: "Antigravity".to_owned(),
        requests: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        cost_usd: 0.0,
    };

    let mut model_map: HashMap<(u8, String, String), UsageModelBreakdown> = HashMap::new();
    let mut daily_map: BTreeMap<String, UsageDailyPoint> = BTreeMap::new();

    // Seed continuous date axis for 7d / 30d so daily trend bars never have missing day gaps
    let seed_days = match range {
        "7d" => Some(7),
        "30d" => Some(30),
        _ => None,
    };
    if let Some(n) = seed_days {
        let today = now_local.date_naive();
        for offset in (0..n).rev() {
            let d = (today - Duration::days(offset)).format("%Y-%m-%d").to_string();
            daily_map.insert(
                d.clone(),
                UsageDailyPoint {
                    day: d,
                    requests: 0,
                    total_tokens: 0,
                    codex_tokens: 0,
                    antigravity_tokens: 0,
                    cost_usd: 0.0,
                },
            );
        }
    }

    for ev in events {
        if let Some(cut) = cutoff_ts {
            if ev.ts_secs < cut {
                continue;
            }
        }
        let ev_total = ev
            .uncached_input
            .saturating_add(ev.cache_read)
            .saturating_add(ev.cache_write)
            .saturating_add(ev.output);
        let cost = estimate_event_cost_usd(ev);

        totals.requests += 1;
        totals.input_tokens += ev.uncached_input;
        totals.cache_read_tokens += ev.cache_read;
        totals.cache_write_tokens += ev.cache_write;
        totals.output_tokens += ev.output;
        totals.reasoning_tokens += ev.reasoning;
        totals.total_tokens += ev_total;
        totals.cost_usd += cost;

        let p_bucket = match ev.platform {
            UsagePlatform::Codex => &mut codex_p,
            UsagePlatform::Antigravity => &mut agy_p,
        };
        p_bucket.requests += 1;
        p_bucket.input_tokens += ev.uncached_input;
        p_bucket.cache_read_tokens += ev.cache_read;
        p_bucket.output_tokens += ev.output;
        p_bucket.total_tokens += ev_total;
        p_bucket.cost_usd += cost;

        let source_label = resolve_source_display_label(ev.platform, &ev.source_key, provider_names);
        let p_tag = match ev.platform {
            UsagePlatform::Codex => 0u8,
            UsagePlatform::Antigravity => 1u8,
        };
        let key = (p_tag, source_label.clone(), ev.model.clone());
        let entry = model_map.entry(key).or_insert_with(|| UsageModelBreakdown {
            platform: ev.platform,
            source_label,
            model: ev.model.clone(),
            requests: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            output_tokens: 0,
            total_tokens: 0,
            cost_usd: 0.0,
        });
        entry.requests += 1;
        entry.input_tokens += ev.uncached_input;
        entry.cache_read_tokens += ev.cache_read;
        entry.output_tokens += ev.output;
        entry.total_tokens += ev_total;
        entry.cost_usd += cost;

        let day_entry = daily_map
            .entry(ev.day_key.clone())
            .or_insert_with(|| UsageDailyPoint {
                day: ev.day_key.clone(),
                requests: 0,
                total_tokens: 0,
                codex_tokens: 0,
                antigravity_tokens: 0,
                cost_usd: 0.0,
            });
        day_entry.requests += 1;
        day_entry.total_tokens += ev_total;
        match ev.platform {
            UsagePlatform::Codex => day_entry.codex_tokens += ev_total,
            UsagePlatform::Antigravity => day_entry.antigravity_tokens += ev_total,
        }
        day_entry.cost_usd += cost;
    }

    let mut platforms = Vec::new();
    if platform_filter != "antigravity" && codex_p.requests > 0 {
        platforms.push(codex_p);
    }
    if platform_filter != "codex" && agy_p.requests > 0 {
        platforms.push(agy_p);
    }

    let mut models: Vec<UsageModelBreakdown> = model_map.into_values().collect();
    models.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
    });

    let daily: Vec<UsageDailyPoint> = daily_map.into_values().collect();

    UsageSummaryPayload {
        range: range.to_owned(),
        platform_filter: platform_filter.to_owned(),
        totals,
        platforms,
        models,
        daily,
        scanned_files,
        updated_at: Utc::now().to_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn codex_parser_should_deduplicate_totals_and_separate_cached_input() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rollout-test.jsonl");
        let mut f = File::create(&file).unwrap();
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-24T07:00:00Z","type":"session_meta","payload":{{"model_provider":"openai"}}}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-24T07:00:01Z","type":"turn_context","payload":{{"model":"relaya/gpt-6.3-astra"}}}}"#
        )
        .unwrap();
        // First event
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-24T07:00:05Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}},"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}}}}}}}}"#
        )
        .unwrap();
        // Duplicate snapshot (identical total_token_usage) -> must be ignored!
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-24T07:00:06Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}},"last_token_usage":{{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}}}}}}}}"#
        )
        .unwrap();
        // Second real turn (+500 input, +400 cached, +50 output)
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-24T07:01:00Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":1500,"cached_input_tokens":1200,"cache_write_input_tokens":0,"output_tokens":150,"reasoning_output_tokens":70,"total_tokens":1650}},"last_token_usage":{{"input_tokens":500,"cached_input_tokens":400,"cache_write_input_tokens":0,"output_tokens":50,"reasoning_output_tokens":20,"total_tokens":550}}}}}}}}"#
        )
        .unwrap();

        let events = parse_codex_session_file(&file);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].source_key, "relaya");
        assert_eq!(events[0].model, "gpt-6.3-astra");
        assert_eq!(events[0].uncached_input, 200);
        assert_eq!(events[0].cache_read, 800);
        assert_eq!(events[0].output, 100);
        assert_eq!(events[1].uncached_input, 100);
        assert_eq!(events[1].cache_read, 400);
        assert_eq!(events[1].output, 50);
    }

    #[test]
    fn antigravity_parser_should_read_planner_responses_and_skip_checkpoints() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("transcript.jsonl");
        let mut f = File::create(&file).unwrap();
        writeln!(
            f,
            r#"{{"step_index":0,"source":"SYSTEM","type":"CHECKPOINT","created_at":"2026-12-24T06:00:00Z","input_tokens":99999}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-24T06:01:00Z","model":"gemini-4-neon-xhigh","input_tokens":3000,"cache_read_tokens":20000,"output_tokens":500}}"#
        )
        .unwrap();
        writeln!(
            f,
            r#"{{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-24T06:02:00Z","model":"claude-sonnet-5-5-high","input_tokens":1000,"cache_read_tokens":5000,"output_tokens":200}}"#
        )
        .unwrap();

        let events = parse_antigravity_transcript_file(&file);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].source_key, "gemini");
        assert_eq!(events[0].uncached_input, 3000);
        assert_eq!(events[0].cache_read, 20000);
        assert_eq!(events[0].output, 500);
        assert_eq!(events[1].source_key, "claude");
        assert_eq!(events[1].model, "claude-sonnet-5-5-high");
    }
}
