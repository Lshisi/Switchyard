use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use reqwest::Client;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::adapters::codex::oauth::{codex_user_agent, CODEX_ORIGINATOR};
use crate::error::{AppError, AppResult};
use crate::models::{ModelCatalogEntry, ProviderSummary};

/// 6-byte gateway provider slug matching the exact byte length of `"openai"`, so Codex
/// `history_mode = "paginated"` rollout `session_meta` headers can be migrated in-place
/// with zero byte-offset shift.
pub const SWITCHYARD_GATEWAY_PROVIDER_SLUG: &str = "swyard";
/// Legacy gateway provider slug written by v0.1.x releases; still recognized for seamless upgrade.
pub const LEGACY_SWITCHYARD_GATEWAY_PROVIDER_SLUG: &str = "switchyard_gateway";

pub fn is_switchyard_gateway_slug(slug: &str) -> bool {
    slug == SWITCHYARD_GATEWAY_PROVIDER_SLUG || slug == LEGACY_SWITCHYARD_GATEWAY_PROVIDER_SLUG
}
pub const DEFAULT_GATEWAY_PORT: u16 = 3456;
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct GatewayProviderRoute {
    pub provider_id: String,
    pub prefix: String,
    pub name: String,
    pub base_url: String,
    pub wire_api: String,
    pub api_key: Option<String>,
    pub model_ids: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub struct GatewayRouteTable {
    pub local_bearer_token: String,
    pub routes_by_prefix: HashMap<String, GatewayProviderRoute>,
}

/// Manages the local 127.0.0.1 API-Key-only multi-provider router for Codex Relay Mode.
/// Official ChatGPT/Codex accounts NEVER pass through this router.
pub struct GatewayRuntime {
    table: Arc<RwLock<GatewayRouteTable>>,
    bound_port: Mutex<Option<u16>>,
    client: Client,
}

impl Default for GatewayRuntime {
    fn default() -> Self {
        let client = Client::builder()
            .timeout(UPSTREAM_TIMEOUT)
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            table: Arc::new(RwLock::new(GatewayRouteTable::default())),
            bound_port: Mutex::new(None),
            client,
        }
    }
}

/// Computes deterministic, collision-free lowercase ASCII route prefixes for providers
/// (e.g., "Relay A" -> "relaya", "DeepSeek" -> "deepseek").
pub fn build_provider_prefixes(providers: &[ProviderSummary]) -> HashMap<String, String> {
    let mut result = HashMap::new();
    let mut used: HashMap<String, usize> = HashMap::new();

    // Sort deterministically by created_at + id so prefixes never drift across restarts.
    let mut ordered: Vec<&ProviderSummary> = providers.iter().collect();
    ordered.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));

    for p in ordered {
        let base: String = p
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect::<String>()
            .to_ascii_lowercase();
        let base = if base.is_empty() {
            let short: String = p
                .id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(6)
                .collect::<String>()
                .to_ascii_lowercase();
            format!("relay-{short}")
        } else {
            base
        };

        let count = used.entry(base.clone()).or_insert(0);
        *count += 1;
        let final_prefix = if *count == 1 {
            base
        } else {
            let short: String = p
                .id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(4)
                .collect::<String>()
                .to_ascii_lowercase();
            format!("{base}-{short}")
        };
        result.insert(p.id.clone(), final_prefix);
    }

    result
}

impl GatewayRuntime {
    pub fn update_routes(
        &self,
        local_bearer_token: String,
        routes: Vec<GatewayProviderRoute>,
    ) {
        let mut map = HashMap::with_capacity(routes.len());
        for r in routes {
            map.insert(r.prefix.clone(), r);
        }
        let mut guard = match self.table.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.local_bearer_token = local_bearer_token;
        guard.routes_by_prefix = map;
    }

    pub fn active_port(&self) -> Option<u16> {
        self.bound_port.lock().ok().and_then(|g| *g)
    }

    /// Ensures the local 127.0.0.1 HTTP/1.1 router is running and returns its listening port.
    pub async fn ensure_started(&self) -> AppResult<u16> {
        if let Some(port) = self.active_port() {
            return Ok(port);
        }

        let listener = match TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], DEFAULT_GATEWAY_PORT))).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .map_err(|e| AppError::InvalidInput(format!("无法启动本机中转路由监听: {e}")))?,
        };
        let port = listener
            .local_addr()
            .map_err(|e| AppError::InvalidInput(format!("读取本机中转路由端口失败: {e}")))?
            .port();

        {
            let mut guard = self
                .bound_port
                .lock()
                .map_err(|_| AppError::LockPoisoned)?;
            if let Some(existing) = *guard {
                return Ok(existing);
            }
            *guard = Some(port);
        }

        let table = Arc::clone(&self.table);
        let client = self.client.clone();

        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    continue;
                };
                let io = TokioIo::new(stream);
                let table_req = Arc::clone(&table);
                let client_req = client.clone();

                tokio::spawn(async move {
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let table_inner = Arc::clone(&table_req);
                        let client_inner = client_req.clone();
                        async move {
                            Ok::<_, Infallible>(
                                handle_gateway_request(req, table_inner, client_inner).await,
                            )
                        }
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        Ok(port)
    }
}

fn json_error_response(status: StatusCode, message: &str) -> Response<BoxBody<Bytes, Infallible>> {
    let body = serde_json::json!({
        "error": {
            "message": message,
            "type": "switchyard_gateway_error",
        }
    })
    .to_string();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)).boxed())
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

fn verify_local_bearer(headers: &HeaderMap, expected_token: &str) -> bool {
    if expected_token.is_empty() {
        return true;
    }
    let Some(raw) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let token = raw
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| raw.trim().strip_prefix("bearer "))
        .map(str::trim)
        .unwrap_or("");
    token == expected_token
}

fn resolve_route_and_model(
    table: &GatewayRouteTable,
    requested_model: &str,
) -> Option<(GatewayProviderRoute, String)> {
    let trimmed = requested_model.trim();
    if let Some((prefix, upstream_model)) = trimmed.split_once('/') {
        let key = prefix.to_ascii_lowercase();
        if let Some(route) = table.routes_by_prefix.get(&key) {
            if !upstream_model.trim().is_empty() {
                return Some((route.clone(), upstream_model.trim().to_owned()));
            }
        }
    }

    // Fallback: if model has no prefix, check whether exactly one enabled provider owns it.
    let mut matches: Vec<&GatewayProviderRoute> = table
        .routes_by_prefix
        .values()
        .filter(|r| {
            r.model_ids
                .iter()
                .any(|m| m.eq_ignore_ascii_case(trimmed))
        })
        .collect();
    if matches.len() == 1 {
        return Some((matches.remove(0).clone(), trimmed.to_owned()));
    }
    if table.routes_by_prefix.len() == 1 {
        if let Some(only) = table.routes_by_prefix.values().next() {
            return Some((only.clone(), trimmed.to_owned()));
        }
    }
    None
}

async fn handle_gateway_request(
    req: Request<Incoming>,
    table_lock: Arc<RwLock<GatewayRouteTable>>,
    client: Client,
) -> Response<BoxBody<Bytes, Infallible>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let req_headers = req.headers().clone();

    let snapshot = match table_lock.read() {
        Ok(g) => g.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };

    if path == "/health" {
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_static(br#"{"ok":true}"#)).boxed())
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()));
    }

    if !verify_local_bearer(&req_headers, &snapshot.local_bearer_token) {
        return json_error_response(
            StatusCode::UNAUTHORIZED,
            "Invalid Switchyard local gateway token",
        );
    }

    if method == Method::GET && (path == "/v1/models" || path == "/models") {
        let mut data = Vec::new();
        for route in snapshot.routes_by_prefix.values() {
            for mid in &route.model_ids {
                data.push(serde_json::json!({
                    "id": format!("{}/{mid}", route.prefix),
                    "object": "model",
                    "owned_by": route.name,
                }));
            }
        }
        let body = serde_json::json!({ "object": "list", "data": data }).to_string();
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body)).boxed())
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()));
    }

    if method != Method::POST {
        return json_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "Only GET /v1/models and POST /v1/responses are supported",
        );
    }

    let suffix = if path.ends_with("/responses") {
        "responses"
    } else if path.ends_with("/chat/completions") {
        "chat/completions"
    } else {
        return json_error_response(
            StatusCode::NOT_FOUND,
            &format!("Unsupported local gateway path: {path}"),
        );
    };

    let collected = match req.into_body().collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Failed to read request body: {e}"),
            );
        }
    };

    let mut payload: Value = match serde_json::from_slice(&collected) {
        Ok(v) => v,
        Err(e) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                &format!("Invalid JSON payload: {e}"),
            );
        }
    };

    let requested_model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    let Some((route, upstream_model)) = resolve_route_and_model(&snapshot, &requested_model) else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "未找到与模型「{requested_model}」匹配的已启用中转站，请在 Switchyard 中转页检查是否已启用该供应商"
            ),
        );
    };

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".to_owned(), Value::String(upstream_model));
    }
    let forward_bytes = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(e) => {
            return json_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to serialize upstream payload: {e}"),
            );
        }
    };

    let base = route.base_url.trim().trim_end_matches('/');
    let mut endpoints = vec![format!("{base}/{suffix}")];
    if !base.ends_with("/v1") {
        endpoints.push(format!("{base}/v1/{suffix}"));
    }

    let mut upstream_headers = reqwest::header::HeaderMap::new();
    upstream_headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    if let Some(ref key) = route.api_key {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {trimmed}")) {
                upstream_headers.insert(reqwest::header::AUTHORIZATION, val);
            }
        }
    }
    // Forward Codex Desktop's genuine client headers (User-Agent, Accept, originator, OpenAI-Beta)
    if let Some(ua) = req_headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
    {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(ua) {
            upstream_headers.insert(reqwest::header::USER_AGENT, v);
        }
    } else if let Ok(v) = reqwest::header::HeaderValue::from_str(&codex_user_agent()) {
        upstream_headers.insert(reqwest::header::USER_AGENT, v);
    }
    if let Some(orig) = req_headers
        .get("originator")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
    {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(orig) {
            upstream_headers.insert("originator", v);
        }
    } else {
        upstream_headers.insert("originator", reqwest::header::HeaderValue::from_static(CODEX_ORIGINATOR));
    }
    for pass_hdr in ["accept", "openai-beta"] {
        if let Some(val) = req_headers.get(pass_hdr).and_then(|v| v.to_str().ok()) {
            if let (Ok(name), Ok(hv)) = (
                reqwest::header::HeaderName::from_bytes(pass_hdr.as_bytes()),
                reqwest::header::HeaderValue::from_str(val),
            ) {
                upstream_headers.insert(name, hv);
            }
        }
    }

    let mut upstream_resp = None;
    let mut last_err = String::new();
    for (idx, ep) in endpoints.iter().enumerate() {
        match client
            .post(ep)
            .headers(upstream_headers.clone())
            .body(forward_bytes.clone())
            .send()
            .await
        {
            Ok(resp) => {
                if resp.status().as_u16() == 404 && idx + 1 < endpoints.len() {
                    continue;
                }
                upstream_resp = Some(resp);
                break;
            }
            Err(e) => {
                last_err = format!("连接中转站「{}」失败: {e}", route.name);
            }
        }
    }

    let Some(resp) = upstream_resp else {
        return json_error_response(StatusCode::BAD_GATEWAY, &last_err);
    };

    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = Response::builder().status(status);
    for hdr_name in ["content-type", "cache-control", "x-request-id"] {
        if let Some(val) = resp.headers().get(hdr_name).and_then(|v| v.to_str().ok()) {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(hdr_name.as_bytes()),
                HeaderValue::from_str(val),
            ) {
                builder = builder.header(hn, hv);
            }
        }
    }

    // Stream upstream SSE / JSON chunks straight back to Codex with zero buffering lag.
    let (tx, rx) = mpsc::channel::<Result<Frame<Bytes>, Infallible>>(32);
    let mut byte_stream = resp.bytes_stream();
    tokio::spawn(async move {
        while let Some(chunk_res) = byte_stream.next().await {
            match chunk_res {
                Ok(bytes) if !bytes.is_empty() => {
                    if tx.send(Ok(Frame::data(bytes))).await.is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let boxed_body: BoxBody<Bytes, Infallible> = BodyExt::boxed(StreamBody::new(body_stream));

    builder
        .body(boxed_body)
        .unwrap_or_else(|_| json_error_response(StatusCode::INTERNAL_SERVER_ERROR, "响应构造失败"))
}

/// Builds aggregated routed `ModelCatalogEntry` items across all enabled `responses` providers,
/// transforming each model's `model_id` into `<prefix>/<upstream_model_id>` while preserving
/// exact user sort order, visibility, context window, and `source_name` for provider badges.
pub fn build_aggregated_gateway_models(
    providers: &[ProviderSummary],
    all_models: &[ModelCatalogEntry],
) -> (Vec<ModelCatalogEntry>, HashMap<String, String>) {
    let prefixes = build_provider_prefixes(providers);
    let enabled_ids: HashMap<&str, &ProviderSummary> = providers
        .iter()
        .filter(|p| p.enabled && p.wire_api.eq_ignore_ascii_case("responses"))
        .map(|p| (p.id.as_str(), p))
        .collect();

    let mut routed = Vec::new();
    for m in all_models {
        if m.source_type != "provider" {
            continue;
        }
        let Some(prv) = enabled_ids.get(m.source_id.as_str()) else {
            continue;
        };
        let Some(prefix) = prefixes.get(&prv.id) else {
            continue;
        };
        let mut entry = m.clone();
        entry.source_name = prv.name.clone();
        entry.model_id = format!("{prefix}/{}", m.model_id);
        routed.push(entry);
    }

    (routed, prefixes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_resolution_should_strip_provider_prefix_and_select_upstream() {
        let mut table = GatewayRouteTable {
            local_bearer_token: "sy_gw_test".to_owned(),
            routes_by_prefix: HashMap::new(),
        };
        table.routes_by_prefix.insert(
            "relaya".to_owned(),
            GatewayProviderRoute {
                provider_id: "p1".to_owned(),
                prefix: "relaya".to_owned(),
                name: "RelayA".to_owned(),
                base_url: "https://relay-a.example.test/v1".to_owned(),
                wire_api: "responses".to_owned(),
                api_key: Some("sk-1".to_owned()),
                model_ids: vec!["gpt-6.3-astra".to_owned()],
            },
        );
        table.routes_by_prefix.insert(
            "deepseek".to_owned(),
            GatewayProviderRoute {
                provider_id: "p2".to_owned(),
                prefix: "deepseek".to_owned(),
                name: "DeepSeek".to_owned(),
                base_url: "https://api.deepseek.com/v1".to_owned(),
                wire_api: "responses".to_owned(),
                api_key: Some("sk-2".to_owned()),
                model_ids: vec!["deepseek-v4-pro".to_owned()],
            },
        );

        let (r1, m1) = resolve_route_and_model(&table, "relaya/gpt-6.3-astra").unwrap();
        assert_eq!(r1.name, "RelayA");
        assert_eq!(m1, "gpt-6.3-astra");

        let (r2, m2) = resolve_route_and_model(&table, "deepseek/deepseek-v4-pro").unwrap();
        assert_eq!(r2.name, "DeepSeek");
        assert_eq!(m2, "deepseek-v4-pro");
    }
}
