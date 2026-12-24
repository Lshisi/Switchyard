use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::Client;
use serde::Serialize;
use serde_json::Value;

use crate::adapters::codex::auth_store::{default_codex_home, CodexCredentialBlob};
use crate::adapters::codex::gateway::{
    build_aggregated_gateway_models, SWITCHYARD_GATEWAY_PROVIDER_SLUG,
};
use crate::adapters::codex::oauth::{codex_user_agent, CODEX_ORIGINATOR};
use crate::adapters::codex::quota::fetch_codex_usage;
use crate::core::atomic_config::{
    render_codex_catalog_patch, render_codex_provider_toml, write_config_atomic, CodexProviderPatch,
};
use crate::error::{AppError, AppResult};
use crate::models::{ConnectivityTestResult, ModelCatalogEntry, ProviderSummary};

pub const SWITCHYARD_MODEL_CATALOG_FILENAME: &str = "switchyard-model-catalog.json";
const OFFICIAL_CODEX_MODELS_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/models";
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct OfficialCodexModelInfo {
    pub slug: String,
    pub display_name: String,
    pub context_window: Option<i64>,
    pub visible: bool,
    pub priority: i64,
}

#[derive(Debug, Serialize)]
struct CodexReasoningLevel {
    effort: &'static str,
    description: &'static str,
}

#[derive(Debug, Serialize)]
struct CodexCatalogFile {
    models: Vec<Value>,
}

/// Builds a deterministic, TOML-safe `[model_providers.<slug>]` identifier for a managed provider.
pub fn provider_toml_slug(provider_id: &str) -> String {
    let short: String = provider_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    format!("switchyard_{short}")
}

const DEFAULT_CODEX_BASE_INSTRUCTIONS: &str =
    "You are Codex, an expert software engineering assistant.";

fn has_valid_instructions(obj: &serde_json::Map<String, Value>) -> bool {
    let has_base = obj
        .get("base_instructions")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_template = obj
        .get("model_messages")
        .and_then(|mm| mm.get("instructions_template"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    has_base || has_template
}

fn is_valid_codex_model_template(item: &Value) -> bool {
    let Some(obj) = item.as_object() else {
        return false;
    };
    let has_shell = obj
        .get("shell_type")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    has_shell && has_valid_instructions(obj)
}

fn ingest_catalog_file(path: &Path, map: &mut HashMap<String, Value>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(arr) = val.get("models").and_then(Value::as_array) else {
        return;
    };
    for item in arr {
        if !is_valid_codex_model_template(item) {
            continue;
        }
        let Some(slug) = item
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        map.entry(slug.to_owned()).or_insert_with(|| item.clone());
        if let Some((_, tail)) = slug.rsplit_once('/') {
            if !tail.is_empty() {
                map.entry(tail.to_owned()).or_insert_with(|| item.clone());
            }
        }
    }
}

fn load_existing_catalog_templates(
    codex_home: Option<&Path>,
    extra_cache_file: Option<&Path>,
) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(cache) = extra_cache_file {
        candidates.push(cache.to_path_buf());
    }

    let global_home = default_codex_home();
    let mut homes: Vec<PathBuf> = Vec::new();
    if let Some(home) = codex_home {
        homes.push(home.to_path_buf());
        if home != global_home {
            homes.push(global_home);
        }
    }

    // Prefer Codex's live official models_cache.json first, then third-party catalogs, then valid existing switchyard entries.
    for file_name in [
        "models_cache.json",
        "cockpit-model-catalog.json",
        "magpie-models.json",
        SWITCHYARD_MODEL_CATALOG_FILENAME,
    ] {
        for home in &homes {
            candidates.push(home.join(file_name));
        }
    }

    for path in candidates {
        ingest_catalog_file(&path, &mut map);
    }
    map
}

fn default_reasoning_levels() -> Vec<CodexReasoningLevel> {
    vec![
        CodexReasoningLevel {
            effort: "low",
            description: "Fast responses with light reasoning",
        },
        CodexReasoningLevel {
            effort: "medium",
            description: "Balanced speed and reasoning depth",
        },
        CodexReasoningLevel {
            effort: "high",
            description: "Deep reasoning for complex coding tasks",
        },
    ]
}

/// Generates Codex's `model_catalog_json` payload preserving exact user sort order (`priority: 0, 1, 2...`),
/// visibility (`list` vs `hide`), and all mandatory Codex `ModelInfo` fields (`shell_type`, instructions, etc.).
pub fn build_codex_catalog_json(
    models: &[ModelCatalogEntry],
    codex_home: Option<&Path>,
) -> AppResult<Vec<u8>> {
    build_codex_catalog_json_with_cache(models, codex_home, None)
}

pub fn build_codex_catalog_json_with_cache(
    models: &[ModelCatalogEntry],
    codex_home: Option<&Path>,
    extra_cache_file: Option<&Path>,
) -> AppResult<Vec<u8>> {
    let templates = load_existing_catalog_templates(codex_home, extra_cache_file);
    let levels = serde_json::to_value(default_reasoning_levels())?;

    // Fallback instructions borrowed from any valid cached official model when available,
    // or a clean minimal system prompt so Codex always parses custom/relay models without error.
    let fallback_base_instructions: String = templates
        .values()
        .find_map(|v| {
            v.get("base_instructions")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_CODEX_BASE_INSTRUCTIONS.to_owned());

    let fallback_model_messages: Option<Value> = templates.values().find_map(|v| {
        let mm = v.get("model_messages")?;
        let has_tpl = mm
            .get("instructions_template")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if has_tpl {
            Some(mm.clone())
        } else {
            None
        }
    });

    // Order visible models first in exact user drag order, then hidden models so Codex picker stays aligned.
    let mut ordered: Vec<&ModelCatalogEntry> = models.iter().filter(|m| m.available && m.visible).collect();
    ordered.extend(models.iter().filter(|m| m.available && !m.visible));

    let mut entries = Vec::with_capacity(ordered.len());
    for (idx, m) in ordered.into_iter().enumerate() {
        let template_hit = templates.get(&m.model_id).or_else(|| {
            m.model_id
                .rsplit_once('/')
                .and_then(|(_, tail)| templates.get(tail))
        });

        let mut obj = template_hit
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        // For relay provider models, suffix the provider name onto display_name (like Magpie:
        // "GPT-6.3-Astra · RelayA") so multi-provider users can tell them apart at a glance while
        // keeping `slug` strictly equal to the routed or upstream model ID.
        let bare_slug = m
            .model_id
            .rsplit_once('/')
            .map_or(m.model_id.as_str(), |(_, tail)| tail);
        let effective_display_name = if m.source_type == "provider"
            && !m.source_name.trim().is_empty()
        {
            let base_name = if m.display_name.eq_ignore_ascii_case(&m.model_id)
                || m.display_name.eq_ignore_ascii_case(bare_slug)
            {
                obj.get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&m.display_name)
                    .to_owned()
            } else {
                m.display_name.clone()
            };
            let provider_tag = m.source_name.trim();
            if base_name
                .to_ascii_lowercase()
                .contains(&provider_tag.to_ascii_lowercase())
            {
                base_name
            } else {
                format!("{base_name} · {provider_tag}")
            }
        } else {
            m.display_name.clone()
        };

        obj.insert("slug".to_owned(), Value::String(m.model_id.clone()));
        obj.insert(
            "display_name".to_owned(),
            Value::String(effective_display_name.clone()),
        );
        obj.insert(
            "visibility".to_owned(),
            Value::String(if m.visible { "list" } else { "hide" }.to_owned()),
        );
        obj.insert("supported_in_api".to_owned(), Value::Bool(true));
        obj.insert("priority".to_owned(), Value::from(idx));
        if let Some(ctx) = m.context_window {
            obj.insert("context_window".to_owned(), Value::from(ctx));
        } else {
            obj.entry("context_window".to_owned())
                .or_insert_with(|| Value::from(272_000_i64));
        }

        // Guarantee all mandatory Codex ModelInfo schema fields exist.
        obj.entry("description".to_owned())
            .or_insert_with(|| Value::String(effective_display_name));
        obj.entry("shell_type".to_owned())
            .or_insert_with(|| Value::String("unified_exec".to_owned()));
        obj.entry("default_reasoning_level".to_owned())
            .or_insert_with(|| Value::String("medium".to_owned()));
        obj.entry("supported_reasoning_levels".to_owned())
            .or_insert_with(|| levels.clone());
        obj.entry("apply_patch_tool_type".to_owned())
            .or_insert_with(|| Value::String("freeform".to_owned()));
        obj.entry("truncation_policy".to_owned())
            .or_insert_with(|| serde_json::json!({ "mode": "tokens", "limit": 10000 }));
        obj.entry("input_modalities".to_owned())
            .or_insert_with(|| serde_json::json!(["text", "image"]));
        obj.entry("effective_context_window_percent".to_owned())
            .or_insert_with(|| Value::from(95_i64));
        obj.entry("supports_parallel_tool_calls".to_owned())
            .or_insert_with(|| Value::Bool(true));
        obj.entry("supports_reasoning_summaries".to_owned())
            .or_insert_with(|| Value::Bool(true));
        obj.entry("support_verbosity".to_owned())
            .or_insert_with(|| Value::Bool(false));
        obj.entry("default_verbosity".to_owned())
            .or_insert(Value::Null);
        obj.entry("experimental_supported_tools".to_owned())
            .or_insert_with(|| serde_json::json!([]));

        if !has_valid_instructions(&obj) {
            if let Some(ref mm) = fallback_model_messages {
                obj.insert("model_messages".to_owned(), mm.clone());
            } else {
                obj.insert(
                    "base_instructions".to_owned(),
                    Value::String(fallback_base_instructions.clone()),
                );
            }
        }

        entries.push(Value::Object(obj));
    }

    let payload = CodexCatalogFile { models: entries };
    Ok(serde_json::to_vec_pretty(&payload)?)
}

pub fn build_provider_catalog_json(models: &[ModelCatalogEntry]) -> AppResult<Vec<u8>> {
    build_codex_catalog_json(models, None)
}

/// Synchronizes Switchyard's model ordering, visibility, and default selection into
/// `<codex_home>/switchyard-model-catalog.json` and `<codex_home>/config.toml`.
pub fn sync_model_catalog_to_codex_home(
    codex_home: &Path,
    all_models: &[ModelCatalogEntry],
    active_provider_id: Option<&str>,
    only_if_switchyard_active: bool,
) -> AppResult<bool> {
    sync_model_catalog_to_codex_home_with_cache(
        codex_home,
        all_models,
        active_provider_id,
        only_if_switchyard_active,
        None,
    )
}

pub fn sync_model_catalog_to_codex_home_with_cache(
    codex_home: &Path,
    all_models: &[ModelCatalogEntry],
    active_provider_id: Option<&str>,
    only_if_switchyard_active: bool,
    extra_cache_file: Option<&Path>,
) -> AppResult<bool> {
    let config_path = codex_home.join("config.toml");
    let existing = if config_path.is_file() {
        std::fs::read_to_string(&config_path)?
    } else {
        String::new()
    };

    if only_if_switchyard_active && !existing.contains(SWITCHYARD_MODEL_CATALOG_FILENAME) {
        return Ok(false);
    }

    let scoped: Vec<ModelCatalogEntry> = if let Some(pid) = active_provider_id {
        all_models
            .iter()
            .filter(|m| m.source_type == "provider" && m.source_id == pid)
            .cloned()
            .collect()
    } else {
        all_models
            .iter()
            .filter(|m| m.source_type == "official")
            .cloned()
            .collect()
    };

    if scoped.is_empty() {
        return Ok(false);
    }

    std::fs::create_dir_all(codex_home)?;
    let catalog_path = codex_home.join(SWITCHYARD_MODEL_CATALOG_FILENAME);
    let bytes = build_codex_catalog_json_with_cache(&scoped, Some(codex_home), extra_cache_file)?;
    write_config_atomic(&catalog_path, &bytes)?;

    let default_model = scoped
        .iter()
        .find(|m| m.visible && m.is_default)
        .or_else(|| scoped.iter().find(|m| m.visible))
        .map(|m| m.model_id.as_str());

    let updated_toml = render_codex_catalog_patch(
        &existing,
        SWITCHYARD_MODEL_CATALOG_FILENAME,
        default_model,
    )?;
    if updated_toml != existing {
        write_config_atomic(&config_path, updated_toml.as_bytes())?;
    }

    Ok(true)
}

/// Applies a single relay provider onto a target `codex_home` directory (`config.toml` + catalog JSON).
/// Preserves existing comments and unmanaged TOML tables.
pub fn apply_provider_to_codex_home(
    codex_home: &Path,
    provider: &ProviderSummary,
    api_key: Option<&str>,
    provider_models: &[ModelCatalogEntry],
    selected_model_id: Option<&str>,
) -> AppResult<PathBuf> {
    if !provider.wire_api.eq_ignore_ascii_case("responses") {
        return Err(AppError::InvalidInput(format!(
            "中转站「{}」协议为 {}，Codex 直连要求 Responses API（wire_api = \"responses\"）",
            provider.name, provider.wire_api
        )));
    }

    let model_id = selected_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            provider_models
                .iter()
                .find(|m| m.visible && m.is_default)
                .map(|m| m.model_id.clone())
        })
        .or_else(|| {
            provider_models
                .iter()
                .find(|m| m.visible)
                .map(|m| m.model_id.clone())
        })
        .ok_or_else(|| {
            AppError::InvalidInput("请先为该中转站添加至少一个可见模型（或点击拉取模型）".to_owned())
        })?;

    std::fs::create_dir_all(codex_home)?;

    let catalog_path = if provider_models.iter().any(|m| m.visible && m.available) {
        let path = codex_home.join(SWITCHYARD_MODEL_CATALOG_FILENAME);
        let bytes = build_codex_catalog_json(provider_models, Some(codex_home))?;
        write_config_atomic(&path, &bytes)?;
        Some(SWITCHYARD_MODEL_CATALOG_FILENAME)
    } else {
        None
    };

    let config_path = codex_home.join("config.toml");
    let existing = if config_path.is_file() {
        std::fs::read_to_string(&config_path)?
    } else {
        String::new()
    };

    let slug = provider_toml_slug(&provider.id);

    let updated = render_codex_provider_toml(
        &existing,
        &CodexProviderPatch {
            provider_slug: &slug,
            provider_name: &provider.name,
            base_url: &provider.base_url,
            wire_api: &provider.wire_api,
            model_id: &model_id,
            catalog_json_path: catalog_path,
            bearer_token: api_key,
        },
    )?;

    write_config_atomic(&config_path, updated.as_bytes())?;
    Ok(config_path)
}

/// Applies Switchyard's API-Key-only local multi-provider relay router (`switchyard_gateway`)
/// onto `codex_home`, exposing all enabled relay providers' models in exact user drag order.
pub fn apply_gateway_to_codex_home(
    codex_home: &Path,
    port: u16,
    local_bearer_token: &str,
    providers: &[ProviderSummary],
    all_models: &[ModelCatalogEntry],
    extra_cache_file: Option<&Path>,
) -> AppResult<PathBuf> {
    let (aggregated, _) = build_aggregated_gateway_models(providers, all_models);
    let default_model = aggregated
        .iter()
        .find(|m| m.visible && m.available && m.is_default)
        .or_else(|| aggregated.iter().find(|m| m.visible && m.available))
        .map(|m| m.model_id.clone())
        .ok_or_else(|| {
            AppError::InvalidInput(
                "当前已启用的中转站没有可用模型，请先勾选启用至少一个 Responses API 中转站并拉取模型".to_owned(),
            )
        })?;

    std::fs::create_dir_all(codex_home)?;
    let catalog_path = codex_home.join(SWITCHYARD_MODEL_CATALOG_FILENAME);
    let bytes = build_codex_catalog_json_with_cache(&aggregated, Some(codex_home), extra_cache_file)?;
    write_config_atomic(&catalog_path, &bytes)?;

    let config_path = codex_home.join("config.toml");
    let existing = if config_path.is_file() {
        std::fs::read_to_string(&config_path)?
    } else {
        String::new()
    };

    let base_url = format!("http://127.0.0.1:{port}/v1");
    let updated = render_codex_provider_toml(
        &existing,
        &CodexProviderPatch {
            provider_slug: SWITCHYARD_GATEWAY_PROVIDER_SLUG,
            provider_name: "Switchyard",
            base_url: &base_url,
            wire_api: "responses",
            model_id: &default_model,
            catalog_json_path: Some(SWITCHYARD_MODEL_CATALOG_FILENAME),
            bearer_token: Some(local_bearer_token),
        },
    )?;

    write_config_atomic(&config_path, updated.as_bytes())?;
    Ok(config_path)
}

/// Updates the aggregated gateway `switchyard-model-catalog.json` (and default `model` in `config.toml`)
/// when the user edits providers, toggles enabled state, or reorders/hides models while relay mode is active.
pub fn sync_gateway_catalog_to_codex_home(
    codex_home: &Path,
    providers: &[ProviderSummary],
    all_models: &[ModelCatalogEntry],
    extra_cache_file: Option<&Path>,
) -> AppResult<bool> {
    let (aggregated, _) = build_aggregated_gateway_models(providers, all_models);
    if !aggregated.iter().any(|m| m.visible && m.available) {
        return Ok(false);
    }

    std::fs::create_dir_all(codex_home)?;
    let catalog_path = codex_home.join(SWITCHYARD_MODEL_CATALOG_FILENAME);
    let bytes = build_codex_catalog_json_with_cache(&aggregated, Some(codex_home), extra_cache_file)?;
    write_config_atomic(&catalog_path, &bytes)?;

    let config_path = codex_home.join("config.toml");
    let existing = if config_path.is_file() {
        std::fs::read_to_string(&config_path)?
    } else {
        String::new()
    };
    let default_model = aggregated
        .iter()
        .find(|m| m.visible && m.available && m.is_default)
        .or_else(|| aggregated.iter().find(|m| m.visible && m.available))
        .map(|m| m.model_id.as_str());
    let updated_toml = render_codex_catalog_patch(
        &existing,
        SWITCHYARD_MODEL_CATALOG_FILENAME,
        default_model,
    )?;
    if updated_toml != existing {
        write_config_atomic(&config_path, updated_toml.as_bytes())?;
    }
    Ok(true)
}

/// Fetches available model IDs directly from a relay provider's `<base_url>/models` endpoint.
/// If `<base_url>/models` returns 404 and `base_url` does not already end with `/v1`, retries `<base_url>/v1/models`.
pub async fn fetch_provider_models(
    base_url: &str,
    api_key: Option<&str>,
) -> AppResult<Vec<String>> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(AppError::InvalidInput(
            "Base URL 必须以 http:// 或 https:// 开头".to_owned(),
        ));
    }

    let client = Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建 HTTP 客户端失败: {e}")))?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {key}")) {
            headers.insert(AUTHORIZATION, val);
        }
    }

    let mut endpoints = vec![format!("{trimmed}/models")];
    if !trimmed.ends_with("/v1") {
        endpoints.push(format!("{trimmed}/v1/models"));
    }

    let mut last_err: Option<AppError> = None;
    for (idx, endpoint) in endpoints.iter().enumerate() {
        let response = match client.get(endpoint).headers(headers.clone()).send().await {
            Ok(resp) => resp,
            Err(e) => {
                last_err = Some(AppError::InvalidInput(format!("拉取模型列表失败: {e}")));
                continue;
            }
        };

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            return parse_openai_models_response(&body);
        }
        let err = AppError::InvalidInput(format!(
            "上游返回 HTTP {}，无法读取模型列表",
            status.as_u16()
        ));
        if (status.as_u16() == 404 || status.as_u16() == 405) && idx + 1 < endpoints.len() {
            last_err = Some(err);
            continue;
        }
        return Err(err);
    }

    Err(last_err.unwrap_or_else(|| AppError::InvalidInput("无法拉取模型列表".to_owned())))
}

/// Fetches the real Codex official model list directly from OpenAI's official backend API
/// using the user's signed-in Codex OAuth token.
pub async fn fetch_official_codex_models(
    blob: &CodexCredentialBlob,
    client_version: Option<&str>,
) -> AppResult<(Vec<OfficialCodexModelInfo>, Vec<u8>)> {
    let ver = client_version
        .and_then(|raw| raw.split_whitespace().last())
        .map(|s| s.split('-').next().unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("0.180.0");

    let endpoint = format!("{OFFICIAL_CODEX_MODELS_ENDPOINT}?client_version={ver}");
    let client = Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .map_err(|e| AppError::InvalidInput(format!("创建 HTTP 客户端失败: {e}")))?;

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert("originator", HeaderValue::from_static(CODEX_ORIGINATOR));
    if let Ok(ua) = HeaderValue::from_str(&codex_user_agent()) {
        headers.insert(reqwest::header::USER_AGENT, ua);
    }
    let bearer = HeaderValue::from_str(&format!("Bearer {}", blob.access_token))
        .map_err(|_| AppError::InvalidInput("Authorization 头无效".to_owned()))?;
    headers.insert(AUTHORIZATION, bearer);
    if let Some(ref acct_id) = blob.account_id {
        if let Ok(v) = HeaderValue::from_str(acct_id.trim()) {
            headers.insert("ChatGPT-Account-Id", v);
        }
    }

    let response = client
        .get(&endpoint)
        .headers(headers)
        .send()
        .await
        .map_err(|e| AppError::InvalidInput(format!("拉取 Codex 官方模型列表失败: {e}")))?;

    let status = response.status();
    let bytes = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::InvalidInput(format!(
            "OpenAI 官方返回 HTTP {}，无法读取官方模型列表",
            status.as_u16()
        )));
    }

    let parsed = parse_official_codex_models_response(&bytes)?;
    Ok((parsed, bytes.to_vec()))
}

pub fn parse_official_codex_models_response(bytes: &[u8]) -> AppResult<Vec<OfficialCodexModelInfo>> {
    let val: Value = serde_json::from_slice(bytes)?;
    let arr = val
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| val.get("data").and_then(Value::as_array))
        .ok_or_else(|| AppError::InvalidInput("官方响应中未找到 models 列表".to_owned()))?;

    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(slug) = item
            .get("slug")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("display_name")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(slug)
            .to_owned();
        let context_window = item.get("context_window").and_then(Value::as_i64);
        let visibility = item
            .get("visibility")
            .and_then(Value::as_str)
            .unwrap_or("list");
        let visible = !visibility.eq_ignore_ascii_case("hide");
        let priority = item
            .get("priority")
            .and_then(Value::as_i64)
            .unwrap_or(idx as i64);

        if !out.iter().any(|existing: &OfficialCodexModelInfo| existing.slug == slug) {
            out.push(OfficialCodexModelInfo {
                slug: slug.to_owned(),
                display_name,
                context_window,
                visible,
                priority,
            });
        }
    }
    out.sort_by_key(|m| m.priority);
    Ok(out)
}

pub fn parse_openai_models_response(body: &str) -> AppResult<Vec<String>> {
    let val: serde_json::Value = serde_json::from_str(body)?;
    let arr = val
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| val.get("models").and_then(serde_json::Value::as_array))
        .or_else(|| val.as_array())
        .ok_or_else(|| AppError::InvalidInput("响应中未找到 data/models 模型列表".to_owned()))?;

    let mut out = Vec::new();
    for item in arr {
        let id = item
            .as_str()
            .or_else(|| {
                item.get("id")
                    .or_else(|| item.get("slug"))
                    .and_then(serde_json::Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = id {
            if !out.iter().any(|existing| existing == id) {
                out.push(id.to_owned());
            }
        }
    }
    Ok(out)
}

/// Tests live direct connectivity against a raw base URL + optional API key (for use in Add/Edit Provider modal).
pub async fn test_raw_provider_connectivity(
    label: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> ConnectivityTestResult {
    let synthetic = ProviderSummary {
        id: String::new(),
        name: if label.trim().is_empty() {
            "中转站".to_owned()
        } else {
            label.trim().to_owned()
        },
        protocol: "openai".to_owned(),
        wire_api: "responses".to_owned(),
        base_url: base_url.trim().trim_end_matches('/').to_owned(),
        has_api_key: api_key.is_some_and(|k| !k.trim().is_empty()),
        is_active: false,
        enabled: true,
        created_at: String::new(),
    };
    test_provider_connectivity(&synthetic, api_key).await
}

/// Tests live direct connectivity against a relay provider's `/models` endpoint, reporting the exact target URL.
pub async fn test_provider_connectivity(
    provider: &ProviderSummary,
    api_key: Option<&str>,
) -> ConnectivityTestResult {
    let endpoint = format!("{}/models", provider.base_url.trim_end_matches('/'));
    let started = Instant::now();

    let client = match Client::builder().timeout(HTTP_TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => {
            return ConnectivityTestResult {
                ok: false,
                source_label: format!("中转站 · {}", provider.name),
                endpoint,
                http_status: None,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("创建 HTTP 客户端失败: {e}"),
            };
        }
    };

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {key}")) {
            headers.insert(AUTHORIZATION, val);
        }
    }

    match client.get(&endpoint).headers(headers).send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let latency_ms = started.elapsed().as_millis() as u64;
            let body = resp.text().await.unwrap_or_default();
            if (200..300).contains(&status) {
                let count = parse_openai_models_response(&body)
                    .map(|v| v.len())
                    .unwrap_or(0);
                ConnectivityTestResult {
                    ok: true,
                    source_label: format!("中转站 · {}", provider.name),
                    endpoint,
                    http_status: Some(status),
                    latency_ms,
                    message: if count > 0 {
                        format!("直连正常，发现 {count} 个可用模型")
                    } else {
                        "直连正常".to_owned()
                    },
                }
            } else {
                ConnectivityTestResult {
                    ok: false,
                    source_label: format!("中转站 · {}", provider.name),
                    endpoint,
                    http_status: Some(status),
                    latency_ms,
                    message: format!("上游返回 HTTP {status}"),
                }
            }
        }
        Err(e) => ConnectivityTestResult {
            ok: false,
            source_label: format!("中转站 · {}", provider.name),
            endpoint,
            http_status: None,
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!("连接失败: {e}"),
        },
    }
}

/// Tests direct connectivity for an official Codex account via `wham/usage` (no extra inference token cost).
pub async fn test_official_account_connectivity(
    email: &str,
    blob: &CodexCredentialBlob,
) -> ConnectivityTestResult {
    let endpoint = "https://chatgpt.com/backend-api/wham/usage".to_owned();
    let started = Instant::now();
    match fetch_codex_usage(blob).await {
        Ok(usage) => ConnectivityTestResult {
            ok: true,
            source_label: format!("官方账号 · {email}"),
            endpoint,
            http_status: Some(200),
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!(
                "官方直连正常（已读取 {} 个额度窗口）",
                usage.windows.len()
            ),
        },
        Err(err) => ConnectivityTestResult {
            ok: false,
            source_label: format!("官方账号 · {email}"),
            endpoint,
            http_status: None,
            latency_ms: started.elapsed().as_millis() as u64,
            message: err.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_models_response_should_deduplicate_ids() {
        let json = r#"{"data":[{"id":"gpt-5.3-codex"},{"id":"claude-sonnet-4.5"},{"id":"gpt-5.3-codex"}]}"#;
        let ids = parse_openai_models_response(json).unwrap();
        assert_eq!(ids, vec!["gpt-5.3-codex", "claude-sonnet-4.5"]);
    }

    #[test]
    fn apply_provider_should_write_catalog_and_preserve_comments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "# personal comment\napproval_policy = \"on-request\"\n",
        )
        .unwrap();

        let provider = ProviderSummary {
            id: "abcd1234-5678".to_owned(),
            name: "Fast Relay".to_owned(),
            protocol: "openai".to_owned(),
            wire_api: "responses".to_owned(),
            base_url: "https://relay.example.test/v1".to_owned(),
            has_api_key: true,
            is_active: false,
            enabled: true,
            created_at: "2026-12-24T00:00:00Z".to_owned(),
        };
        let models = vec![
            ModelCatalogEntry {
                id: "m1".to_owned(),
                source_type: "provider".to_owned(),
                source_id: provider.id.clone(),
                source_name: provider.name.clone(),
                model_id: "gpt-5.3-codex".to_owned(),
                display_name: "GPT-5.3 Codex".to_owned(),
                context_window: Some(200_000),
                available: true,
                visible: true,
                sort_order: 0,
                favorite: true,
                group_name: None,
                is_default: true,
            },
            ModelCatalogEntry {
                id: "m2".to_owned(),
                source_type: "provider".to_owned(),
                source_id: provider.id.clone(),
                source_name: provider.name.clone(),
                model_id: "hidden-model".to_owned(),
                display_name: "Hidden".to_owned(),
                context_window: None,
                available: true,
                visible: false,
                sort_order: 1,
                favorite: false,
                group_name: None,
                is_default: false,
            },
        ];

        apply_provider_to_codex_home(dir.path(), &provider, Some("sk-test"), &models, None)
            .unwrap();

        let toml_out = std::fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert!(toml_out.contains("# personal comment"));
        assert!(toml_out.contains("approval_policy = \"on-request\""));
        assert!(toml_out.contains("model_provider = \"switchyard_abcd12345678\""));
        assert!(toml_out.contains("model = \"gpt-5.3-codex\""));
        assert!(toml_out.contains("requires_openai_auth = false"));

        let catalog_out =
            std::fs::read_to_string(dir.path().join(SWITCHYARD_MODEL_CATALOG_FILENAME)).unwrap();
        let catalog_val: Value = serde_json::from_str(&catalog_out).unwrap();
        let items = catalog_val["models"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["slug"], "gpt-5.3-codex");
        assert_eq!(items[0]["display_name"], "GPT-5.3 Codex · Fast Relay");
        assert_eq!(items[0]["visibility"], "list");
        assert_eq!(items[0]["priority"], 0);
        assert_eq!(items[1]["slug"], "hidden-model");
        assert_eq!(items[1]["visibility"], "hide");
        assert_eq!(items[1]["priority"], 1);
        for item in items {
            assert!(
                is_valid_codex_model_template(item),
                "emitted model entry must contain shell_type and instructions: {item}"
            );
        }
    }
}
