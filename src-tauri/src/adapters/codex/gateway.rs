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
    let query = req.uri().query().map(ToOwned::to_owned);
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

    let Some(suffix) = resolve_gateway_post_suffix(&path) else {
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

    rewrite_upstream_payload(&mut payload, &requested_model, &upstream_model);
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
    let qs = query
        .as_deref()
        .filter(|q| !q.is_empty())
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let mut endpoints = vec![format!("{base}/{suffix}{qs}")];
    if !base.ends_with("/v1") {
        endpoints.push(format!("{base}/v1/{suffix}{qs}"));
    }

    let upstream_headers = build_upstream_headers(
        &req_headers,
        route.api_key.as_deref(),
        &requested_model,
        &upstream_model,
    );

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
    let builder = copy_response_headers(resp.headers(), Response::builder().status(status));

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

fn resolve_gateway_post_suffix(path: &str) -> Option<&'static str> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.ends_with("/responses/compact") {
        Some("responses/compact")
    } else if trimmed.ends_with("/responses/input_tokens") {
        Some("responses/input_tokens")
    } else if trimmed.ends_with("/responses") {
        Some("responses")
    } else if trimmed.ends_with("/chat/completions") {
        Some("chat/completions")
    } else {
        None
    }
}

fn rewrite_turn_metadata_json(
    raw: &str,
    requested_model: &str,
    upstream_model: &str,
) -> Option<String> {
    if requested_model.is_empty() || requested_model == upstream_model {
        return None;
    }
    let mut val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object_mut()?;
    let cur_model = obj.get("model").and_then(Value::as_str)?;
    if !cur_model.eq_ignore_ascii_case(requested_model) {
        return None;
    }
    obj.insert("model".to_owned(), Value::String(upstream_model.to_owned()));
    serde_json::to_string(&val).ok()
}

fn rewrite_upstream_payload(payload: &mut Value, requested_model: &str, upstream_model: &str) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    obj.insert("model".to_owned(), Value::String(upstream_model.to_owned()));
    if let Some(meta_obj) = obj
        .get_mut("client_metadata")
        .and_then(Value::as_object_mut)
    {
        if let Some(raw_meta) = meta_obj
            .get("x-codex-turn-metadata")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        {
            if let Some(rewritten) =
                rewrite_turn_metadata_json(&raw_meta, requested_model, upstream_model)
            {
                meta_obj.insert(
                    "x-codex-turn-metadata".to_owned(),
                    Value::String(rewritten),
                );
            }
        }
    }
}

fn is_standard_hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailers"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn collect_connection_tokens(headers: &HeaderMap) -> Vec<String> {
    let mut tokens = Vec::new();
    for val in headers.get_all("connection") {
        if let Ok(s) = val.to_str() {
            for part in s.split(',') {
                let tok = part.trim().to_ascii_lowercase();
                if !tok.is_empty() {
                    tokens.push(tok);
                }
            }
        }
    }
    tokens
}

fn collect_reqwest_connection_tokens(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    let mut tokens = Vec::new();
    for val in headers.get_all("connection") {
        if let Ok(s) = val.to_str() {
            for part in s.split(',') {
                let tok = part.trim().to_ascii_lowercase();
                if !tok.is_empty() {
                    tokens.push(tok);
                }
            }
        }
    }
    tokens
}

/// Transparently forwards all genuine Codex client headers (`User-Agent`, `Originator`,
/// `Session-Id` / `session_id`, `Thread-Id`, `X-Client-Request-Id`, `X-Codex-*`,
/// `X-OpenAI-Internal-*`, `OpenAI-Beta`, `Accept`, `Accept-Encoding`, etc.) to the upstream
/// relay while stripping hop-by-hop / local-proxy headers and swapping `Authorization`.
fn build_upstream_headers(
    req_headers: &HeaderMap,
    api_key: Option<&str>,
    requested_model: &str,
    upstream_model: &str,
) -> reqwest::header::HeaderMap {
    let conn_tokens = collect_connection_tokens(req_headers);
    let mut out = reqwest::header::HeaderMap::new();

    for (name, val) in req_headers {
        let lname = name.as_str();
        if is_standard_hop_by_hop(lname)
            || matches!(
                lname,
                "host"
                    | "authorization"
                    | "content-length"
                    | "forwarded"
                    | "x-forwarded-for"
                    | "x-forwarded-host"
                    | "x-forwarded-proto"
            )
            || conn_tokens.iter().any(|tok| tok == lname)
        {
            continue;
        }

        let Ok(req_name) = reqwest::header::HeaderName::from_bytes(lname.as_bytes()) else {
            continue;
        };

        if lname == "x-codex-turn-metadata" {
            if let Ok(raw) = val.to_str() {
                if let Some(rewritten) =
                    rewrite_turn_metadata_json(raw, requested_model, upstream_model)
                {
                    if let Ok(hv) = reqwest::header::HeaderValue::from_str(&rewritten) {
                        out.append(req_name, hv);
                        continue;
                    }
                }
            }
        }

        if let Ok(req_val) = reqwest::header::HeaderValue::from_bytes(val.as_bytes()) {
            out.append(req_name, req_val);
        }
    }

    if !out.contains_key(reqwest::header::CONTENT_TYPE) {
        out.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
    }
    if !out.contains_key(reqwest::header::USER_AGENT) {
        if let Ok(v) = reqwest::header::HeaderValue::from_str(&codex_user_agent()) {
            out.insert(reqwest::header::USER_AGENT, v);
        }
    }
    if !out.contains_key("originator") {
        out.insert(
            "originator",
            reqwest::header::HeaderValue::from_static(CODEX_ORIGINATOR),
        );
    }

    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        if let Ok(val) = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}")) {
            out.insert(reqwest::header::AUTHORIZATION, val);
        }
    }

    out
}

/// Forwards upstream response headers (including `x-codex-turn-state`, `openai-model`,
/// `content-encoding`, `x-ratelimit-*`, `retry-after`, etc.) while dropping hop-by-hop
/// headers and `content-length` (since the gateway streams responses with chunked framing).
fn copy_response_headers(
    upstream_headers: &reqwest::header::HeaderMap,
    mut builder: http::response::Builder,
) -> http::response::Builder {
    let conn_tokens = collect_reqwest_connection_tokens(upstream_headers);
    for (name, val) in upstream_headers {
        let lname = name.as_str();
        if is_standard_hop_by_hop(lname)
            || lname == "content-length"
            || conn_tokens.iter().any(|tok| tok == lname)
        {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(lname.as_bytes()),
            HeaderValue::from_bytes(val.as_bytes()),
        ) {
            builder = builder.header(hn, hv);
        }
    }
    builder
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

    #[test]
    fn upstream_headers_should_preserve_all_codex_client_headers_and_strip_hop_by_hop() {
        let mut incoming = HeaderMap::new();
        incoming.insert("host", HeaderValue::from_static("127.0.0.1:3456"));
        incoming.insert("authorization", HeaderValue::from_static("Bearer sy_gw_local"));
        incoming.insert("content-length", HeaderValue::from_static("1234"));
        incoming.insert("connection", HeaderValue::from_static("keep-alive, x-local-hop"));
        incoming.insert("x-local-hop", HeaderValue::from_static("drop-me"));
        incoming.insert("content-type", HeaderValue::from_static("application/json"));
        incoming.insert("accept", HeaderValue::from_static("text/event-stream"));
        incoming.insert("accept-encoding", HeaderValue::from_static("zstd,gzip"));
        incoming.insert(
            "user-agent",
            HeaderValue::from_static("codex_desktop/0.180.0 (Mac OS 27.3.0; arm64)"),
        );
        incoming.insert("originator", HeaderValue::from_static("codex_desktop"));
        incoming.insert("session-id", HeaderValue::from_static("sess-123"));
        incoming.insert("thread-id", HeaderValue::from_static("thread-123"));
        incoming.insert("x-client-request-id", HeaderValue::from_static("req-123"));
        incoming.insert("x-codex-beta-features", HeaderValue::from_static("remote_compaction_v2"));
        incoming.insert("x-codex-window-id", HeaderValue::from_static("sess-123:0"));
        incoming.insert("x-codex-turn-state", HeaderValue::from_static("opaque-state"));
        incoming.insert(
            "x-codex-turn-metadata",
            HeaderValue::from_static(r#"{"session_id":"sess-123","model":"sadai/gpt-6.3-astra"}"#),
        );
        incoming.insert(
            "x-openai-internal-codex-responses-lite",
            HeaderValue::from_static("true"),
        );

        let out = build_upstream_headers(
            &incoming,
            Some("sk-upstream-secret"),
            "sadai/gpt-6.3-astra",
            "gpt-6.3-astra",
        );

        assert_eq!(out.get("authorization").unwrap(), "Bearer sk-upstream-secret");
        assert!(out.get("host").is_none());
        assert!(out.get("content-length").is_none());
        assert!(out.get("connection").is_none());
        assert!(out.get("x-local-hop").is_none());

        assert_eq!(out.get("originator").unwrap(), "codex_desktop");
        assert_eq!(out.get("session-id").unwrap(), "sess-123");
        assert_eq!(out.get("thread-id").unwrap(), "thread-123");
        assert_eq!(out.get("x-client-request-id").unwrap(), "req-123");
        assert_eq!(out.get("x-codex-beta-features").unwrap(), "remote_compaction_v2");
        assert_eq!(out.get("x-codex-window-id").unwrap(), "sess-123:0");
        assert_eq!(out.get("x-codex-turn-state").unwrap(), "opaque-state");
        assert_eq!(out.get("x-openai-internal-codex-responses-lite").unwrap(), "true");
        assert_eq!(out.get("accept-encoding").unwrap(), "zstd,gzip");

        let meta: Value =
            serde_json::from_str(out.get("x-codex-turn-metadata").unwrap().to_str().unwrap())
                .unwrap();
        assert_eq!(meta["model"], "gpt-6.3-astra");
        assert_eq!(meta["session_id"], "sess-123");
    }

    #[test]
    fn rewrite_upstream_payload_should_strip_prefix_in_model_and_client_metadata() {
        let mut payload = serde_json::json!({
            "model": "sadai/gpt-6.3-astra",
            "client_metadata": {
                "x-codex-turn-metadata": r#"{"turn_id":"t1","model":"sadai/gpt-6.3-astra"}"#,
                "session_id": "s1"
            }
        });
        rewrite_upstream_payload(&mut payload, "sadai/gpt-6.3-astra", "gpt-6.3-astra");
        assert_eq!(payload["model"], "gpt-6.3-astra");
        let inner: Value = serde_json::from_str(
            payload["client_metadata"]["x-codex-turn-metadata"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(inner["model"], "gpt-6.3-astra");
        assert_eq!(inner["turn_id"], "t1");
    }

    #[test]
    fn copy_response_headers_should_preserve_codex_state_and_drop_hop_by_hop() {
        let mut upstream = reqwest::header::HeaderMap::new();
        upstream.insert("content-type", reqwest::header::HeaderValue::from_static("text/event-stream"));
        upstream.insert("content-encoding", reqwest::header::HeaderValue::from_static("zstd"));
        upstream.insert("x-codex-turn-state", reqwest::header::HeaderValue::from_static("turn-token-1"));
        upstream.insert("openai-model", reqwest::header::HeaderValue::from_static("gpt-6.3-astra"));
        upstream.insert("content-length", reqwest::header::HeaderValue::from_static("999"));
        upstream.insert("transfer-encoding", reqwest::header::HeaderValue::from_static("chunked"));
        upstream.insert("connection", reqwest::header::HeaderValue::from_static("keep-alive"));

        let resp = copy_response_headers(&upstream, Response::builder().status(StatusCode::OK))
            .body(())
            .unwrap();
        assert_eq!(resp.headers().get("content-type").unwrap(), "text/event-stream");
        assert_eq!(resp.headers().get("content-encoding").unwrap(), "zstd");
        assert_eq!(resp.headers().get("x-codex-turn-state").unwrap(), "turn-token-1");
        assert_eq!(resp.headers().get("openai-model").unwrap(), "gpt-6.3-astra");
        assert!(resp.headers().get("content-length").is_none());
        assert!(resp.headers().get("transfer-encoding").is_none());
        assert!(resp.headers().get("connection").is_none());
    }

    #[test]
    fn resolve_gateway_post_suffix_should_support_responses_subpaths() {
        assert_eq!(resolve_gateway_post_suffix("/v1/responses"), Some("responses"));
        assert_eq!(
            resolve_gateway_post_suffix("/v1/responses/compact"),
            Some("responses/compact")
        );
        assert_eq!(
            resolve_gateway_post_suffix("/v1/responses/input_tokens"),
            Some("responses/input_tokens")
        );
        assert_eq!(
            resolve_gateway_post_suffix("/v1/chat/completions"),
            Some("chat/completions")
        );
        assert_eq!(resolve_gateway_post_suffix("/v1/embeddings"), None);
    }
}
