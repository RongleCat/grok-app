//! Verify models for one selected provider without removing configured routes.
use super::*;
use futures_util::{stream, StreamExt};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

const SUCCESS_TTL: Duration = Duration::from_secs(300);
const FAILURE_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
static REFRESH_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
static CATALOGS: LazyLock<std::sync::Mutex<HashMap<String, CachedCatalog>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
static PROBES: LazyLock<std::sync::Mutex<HashMap<String, CachedProbe>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

#[derive(Clone)]
struct CachedCatalog {
    fetched_at: Instant,
    models: Option<Vec<RemoteModel>>,
}
#[derive(Clone, Copy)]
struct CachedProbe {
    checked_at: Instant,
    ok: bool,
}
impl CachedProbe {
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.checked_at)
            < if self.ok { SUCCESS_TTL } else { FAILURE_TTL }
    }
}
// Includes secrets; deliberately not Debug/Serialize/logged.
#[derive(Clone)]
struct ModelTarget {
    cache_key: String,
    base_url: String,
    api_key: String,
    backend: String,
    headers: Vec<ProviderHeaderEntry>,
    model: String,
    request_model: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelsRefreshResult {
    pub providers: ProvidersListResult,
    pub updated: usize,
    pub failed: usize,
}

fn target_for(section: &Section, model: &ProviderModelEntry) -> Option<ModelTarget> {
    let mut fields = section.fields.clone();
    fields.extend(generic_child_fields(section, model, &section.id));
    let backend = normalize_backend(fields.get("api_backend").map(String::as_str));
    let raw_base = crate::relay_stream_proxy::effective_upstream_base(&fields);
    let base_url =
        normalize_openai_base_url(&raw_base, &backend, base_url_full_path_from_fields(&fields));
    let api_key = fields.get("api_key")?.trim().to_string();
    if api_key.is_empty() || !(base_url.starts_with("https://") || base_url.starts_with("http://"))
    {
        return None;
    }
    let mut headers = decode_extra_headers(fields.get(EXTRA_HEADERS_KEY).map(String::as_str));
    headers.sort_by(|a, b| a.name.cmp(&b.name));
    let request_model = fields
        .get("model")
        .cloned()
        .unwrap_or_else(|| model.id.clone());
    let provider_mode = normalize_provider_mode(
        section
            .fields
            .get(APP_PROVIDER_MODE_KEY)
            .map(String::as_str),
    );
    let material = serde_json::to_vec(&(
        &section.id,
        &base_url,
        &api_key,
        &backend,
        &headers,
        &model.id,
        &request_model,
        &provider_mode,
    ))
    .ok()?;
    Some(ModelTarget {
        cache_key: hex::encode(Sha256::digest(material)),
        base_url,
        api_key,
        backend,
        headers,
        model: model.id.clone(),
        request_model,
    })
}
fn parent_target(section: &Section) -> Option<ModelTarget> {
    let model = section.fields.get("model").unwrap_or(&section.id);
    let parent = section.clone();
    target_for(&parent, &ProviderModelEntry::named(model, model))
}
fn is_chat_model(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    !id.is_empty()
        && !id.split(['-', '/', '_', '.']).any(|p| {
            matches!(
                p,
                "imagine"
                    | "imagen"
                    | "image"
                    | "video"
                    | "embedding"
                    | "embeddings"
                    | "embed"
                    | "rerank"
                    | "reranker"
                    | "tts"
                    | "whisper"
                    | "transcription"
                    | "transcribe"
                    | "sora"
                    | "veo"
                    | "flux"
                    | "dalle"
            )
        })
        && !id.contains("dall-e")
        && !id.contains("stable-diffusion")
}
fn candidate_models(section: &Section, remote: &[RemoteModel]) -> Vec<ProviderModelEntry> {
    let preferred = section.fields.get("model").unwrap_or(&section.id);
    let mut models = decode_app_models(
        section.fields.get(APP_MODELS_KEY).map(String::as_str),
        preferred,
        preferred,
    );
    if !models.iter().any(|m| m.id == *preferred) {
        models.insert(0, ProviderModelEntry::named(preferred, preferred));
    }
    for item in remote.iter().filter(|m| is_chat_model(&m.id)) {
        if let Some(old) = models.iter_mut().find(|m| m.id == item.id) {
            old.context_window = old.context_window.or(item.context_window);
            old.supports_vision = old.supports_vision.or(item.supports_vision);
            old.supports_video = old.supports_video.or(item.supports_video);
        } else {
            models.push(ProviderModelEntry {
                context_window: item.context_window,
                supports_vision: item.supports_vision,
                supports_video: item.supports_video,
                ..ProviderModelEntry::named(&item.id, &item.id)
            });
        }
    }
    normalize_provider_models(&models)
}

/// Process-local verification fails closed on restart and credential changes.
pub(super) fn verification_for(
    section: &Section,
    models: &[ProviderModelEntry],
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let catalog = parent_target(section).and_then(|target| {
        CATALOGS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&target.cache_key)
            .cloned()
    });
    verification_with_catalog(
        section,
        models,
        catalog.as_ref(),
        &PROBES.lock().unwrap_or_else(|e| e.into_inner()),
        Instant::now(),
    )
}

fn verification_with_catalog(
    section: &Section,
    models: &[ProviderModelEntry],
    catalog: Option<&CachedCatalog>,
    probes: &HashMap<String, CachedProbe>,
    now: Instant,
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let native = normalize_provider_mode(
        section
            .fields
            .get(APP_PROVIDER_MODE_KEY)
            .map(String::as_str),
    ) == PROVIDER_MODE_GROK_BUILD_PROXY;
    let eligible = if native {
        let Some(remote) = catalog
            .filter(|c| now.saturating_duration_since(c.fetched_at) < SUCCESS_TTL)
            .and_then(|c| c.models.as_deref())
        else {
            return (None, None);
        };
        let eligible = models
            .iter()
            .filter(|m| is_chat_model(&m.id) && native_model_supported(remote, &m.id))
            .cloned()
            .collect::<Vec<_>>();
        if eligible.is_empty() {
            return (Some(vec![]), Some(vec![]));
        }
        eligible
    } else {
        models.to_vec()
    };
    verification_from_cache(section, &eligible, probes, now)
}

fn native_model_supported(remote: &[RemoteModel], id: &str) -> bool {
    remote
        .iter()
        .any(|r| r.id == id && r.supports_backend_search == Some(true))
}
fn verification_from_cache(
    section: &Section,
    models: &[ProviderModelEntry],
    cache: &HashMap<String, CachedProbe>,
    now: Instant,
) -> (Option<Vec<String>>, Option<Vec<String>>) {
    let mut checked = Vec::new();
    let mut verified = Vec::new();
    for model in models.iter().filter(|m| is_chat_model(&m.id)) {
        let Some(target) = target_for(section, model) else {
            continue;
        };
        let Some(result) = cache.get(&target.cache_key).filter(|p| p.fresh(now)) else {
            continue;
        };
        checked.push(model.id.clone());
        if result.ok {
            verified.push(model.id.clone());
        }
    }
    if checked.is_empty() {
        (None, None)
    } else {
        (Some(checked), Some(verified))
    }
}
fn client(timeout: Duration) -> Option<reqwest::Client> {
    crate::proxy::apply_to_reqwest(reqwest::Client::builder())
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}
fn authenticated(
    request: reqwest::RequestBuilder,
    target: &ModelTarget,
) -> reqwest::RequestBuilder {
    let mut request = request.header("Authorization", format!("Bearer {}", target.api_key));
    if target.backend == "messages" {
        request = request
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", &target.api_key);
    }
    for h in &target.headers {
        request = request.header(&h.name, &h.value);
    }
    request
}
async fn fetch_catalog(target: &ModelTarget) -> Option<Vec<RemoteModel>> {
    let endpoint = models_list_endpoint(&target.base_url).ok()?;
    let response = authenticated(
        client(Duration::from_secs(20))?
            .get(&endpoint)
            .header("Accept", "application/json"),
        target,
    )
    .send()
    .await
    .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = bounded_response_body(response).await?;
    Some(
        parse_remote_models_response(endpoint, std::str::from_utf8(&body).ok()?)
            .ok()?
            .models,
    )
}

fn append_bounded_body(body: &mut Vec<u8>, chunk: &[u8]) -> bool {
    if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
        return false;
    }
    body.extend_from_slice(chunk);
    true
}

async fn bounded_response_body(response: reqwest::Response) -> Option<Vec<u8>> {
    let mut chunks = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = chunks.next().await {
        if !append_bounded_body(&mut body, &chunk.ok()?) {
            return None;
        }
    }
    Some(body)
}

fn requires_completion_token_parameter(status: reqwest::StatusCode, body: &[u8]) -> bool {
    if status != reqwest::StatusCode::BAD_REQUEST {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let error = &value["error"];
    let message = error["message"].as_str().unwrap_or("").to_ascii_lowercase();
    (error["param"].as_str() == Some("max_tokens")
        && error["code"].as_str() == Some("unsupported_parameter"))
        || (message.contains("max_tokens")
            && message.contains("max_completion_tokens")
            && (message.contains("unsupported") || message.contains("not supported")))
}
fn has_error(v: &serde_json::Value) -> bool {
    v.get("error").is_some_and(|e| !e.is_null())
}
fn response_text(v: &serde_json::Value) -> String {
    let mut text = v
        .get("output_text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(items) = v.get("output").and_then(|v| v.as_array()) {
        for item in items {
            if let Some(parts) = item.get("content").and_then(|v| v.as_array()) {
                for part in parts {
                    if matches!(
                        part.get("type").and_then(|v| v.as_str()),
                        Some("output_text" | "text")
                    ) {
                        text.push_str(part.get("text").and_then(|v| v.as_str()).unwrap_or(""));
                    }
                }
            }
        }
    }
    text
}
fn valid_json_reply(backend: &str, v: &serde_json::Value) -> bool {
    if has_error(v) {
        return false;
    }
    match backend {
        "responses" => {
            v.get("status").and_then(|v| v.as_str()) == Some("completed")
                && !response_text(v).trim().is_empty()
        }
        "messages" => v
            .get("content")
            .and_then(|v| v.as_array())
            .is_some_and(|parts| {
                parts.iter().any(|p| {
                    p.get("type").and_then(|v| v.as_str()) == Some("text")
                        && p.get("text")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty())
                })
            }),
        _ => v.pointer("/choices/0/message/content").is_some_and(|c| {
            c.as_str().is_some_and(|s| !s.trim().is_empty())
                || c.as_array().is_some_and(|parts| {
                    parts.iter().any(|p| {
                        p.get("text")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.trim().is_empty())
                    })
                })
        }),
    }
}
#[derive(Default)]
struct ResponseStream {
    pending: String,
    text: String,
    terminal: Option<bool>,
}
impl ResponseStream {
    fn feed(&mut self, chunk: &str) {
        self.pending.push_str(chunk);
        self.pending = self.pending.replace("\r\n", "\n");
        while let Some(end) = self.pending.find("\n\n") {
            let frame = self.pending[..end].to_string();
            self.pending.drain(..end + 2);
            let data = frame
                .lines()
                .filter_map(|l| l.strip_prefix("data:").map(str::trim_start))
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else {
                self.terminal = Some(false);
                return;
            };
            self.event(&v);
            if self.terminal.is_some() {
                return;
            }
        }
    }
    fn event(&mut self, v: &serde_json::Value) {
        if has_error(v) {
            self.terminal = Some(false);
            return;
        }
        match v.get("type").and_then(|v| v.as_str()) {
            Some("response.output_text.delta") => self
                .text
                .push_str(v.get("delta").and_then(|v| v.as_str()).unwrap_or("")),
            Some("response.failed" | "response.incomplete" | "error") => {
                self.terminal = Some(false)
            }
            Some("response.completed") => {
                let r = &v["response"];
                self.terminal = Some(
                    r.get("status")
                        .and_then(|v| v.as_str())
                        .is_none_or(|s| s == "completed")
                        && !has_error(r)
                        && (!self.text.trim().is_empty() || !response_text(r).trim().is_empty()),
                );
            }
            _ => {}
        }
    }
}
async fn probe_model(target: &ModelTarget) -> bool {
    let Some(client) = client(PROBE_TIMEOUT) else {
        return false;
    };
    let (suffix, mut body) = match target.backend.as_str() {
        "responses" => (
            "/responses",
            serde_json::json!({"model":target.request_model,"input":"Reply exactly OK.","max_output_tokens":128,"stream":true}),
        ),
        "messages" => (
            "/messages",
            serde_json::json!({"model":target.request_model,"messages":[{"role":"user","content":"Reply exactly OK."}],"max_tokens":128}),
        ),
        _ => (
            "/chat/completions",
            serde_json::json!({"model":target.request_model,"messages":[{"role":"user","content":"Reply exactly OK."}],"max_tokens":128,"stream":false}),
        ),
    };
    let endpoint = if target.base_url.ends_with(suffix) {
        target.base_url.clone()
    } else {
        format!("{}{suffix}", target.base_url)
    };
    let Ok(mut response) = authenticated(
        client
            .post(&endpoint)
            .header("Accept", "application/json, text/event-stream"),
        target,
    )
    .json(&body)
    .send()
    .await
    else {
        return false;
    };
    // Some Chat Completions models require the newer output-limit parameter.
    // Retry once only for its explicit unsupported-parameter response.
    if target.backend == "chat_completions" && response.status() == reqwest::StatusCode::BAD_REQUEST
    {
        let status = response.status();
        let Some(error_body) = bounded_response_body(response).await else {
            return false;
        };
        if !requires_completion_token_parameter(status, &error_body) {
            return false;
        }
        body.as_object_mut().unwrap().remove("max_tokens");
        body["max_completion_tokens"] = serde_json::json!(128);
        let Ok(retried) = authenticated(
            client
                .post(&endpoint)
                .header("Accept", "application/json, text/event-stream"),
            target,
        )
        .json(&body)
        .send()
        .await
        else {
            return false;
        };
        response = retried;
    }
    if !response.status().is_success() {
        return false;
    }
    let event_stream = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    let mut parsed = ResponseStream::default();
    let mut total = 0;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return false;
        };
        total += chunk.len();
        if total > MAX_RESPONSE_BYTES {
            return false;
        }
        bytes.extend_from_slice(&chunk);
        if event_stream {
            if let Ok(text) = std::str::from_utf8(&bytes) {
                parsed.feed(text);
                bytes.clear();
                if let Some(ok) = parsed.terminal {
                    return ok;
                }
            }
        }
    }
    !event_stream
        && serde_json::from_slice(&bytes)
            .ok()
            .is_some_and(|v| valid_json_reply(&target.backend, &v))
}
fn apply_candidates(
    text: &str,
    snapshot: &Section,
    candidates: &[ProviderModelEntry],
) -> Option<String> {
    let current = parse_model_sections(text)
        .into_iter()
        .find(|s| s.id == snapshot.id)?;
    if current.fields != snapshot.fields {
        return None;
    }
    let mut fields = current.fields.clone();
    fields.insert(APP_MODELS_KEY.into(), encode_app_models(candidates));
    let mut fields: Vec<_> = fields.into_iter().collect();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut next = sync_parent_children(
        &replace_or_append_section(text, &current.id, &fields),
        &current.id,
    );
    // Existing child mappings may be referenced by parked/older chats. Do not
    // rewrite or delete their effective credentials while adding new choices.
    for child in parse_model_sections(text)
        .into_iter()
        .filter(|child| child.fields.get(APP_PARENT_PROVIDER_KEY) == Some(&current.id))
    {
        let mut original_fields: Vec<_> = child.fields.into_iter().collect();
        original_fields.sort_by(|a, b| a.0.cmp(&b.0));
        next = replace_or_append_section(&next, &child.id, &original_fields);
    }
    Some(next)
}
fn selected_section(text: &str, provider_id: Option<&str>) -> Option<Section> {
    let id = provider_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .or_else(|| get_models_default(text))?;
    if is_reserved_custom_provider_id(&id) {
        return None;
    }
    parse_model_sections(text).into_iter().find(|s| {
        s.id == id && is_custom(&s.fields) && !s.fields.contains_key(APP_PARENT_PROVIDER_KEY)
    })
}
pub async fn refresh_provider_models(
    force: bool,
    provider_id: Option<String>,
) -> Result<ProviderModelsRefreshResult, String> {
    let started = Instant::now();
    let _refresh = REFRESH_LOCK.lock().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    let no_change = || -> Result<_, String> {
        Ok(ProviderModelsRefreshResult {
            providers: list_custom_providers()?,
            updated: 0,
            failed: 0,
        })
    };
    let settings = crate::store::load_settings();
    if crate::agent_home_config::normalize_mode(&settings.session_data_mode) == "shared" {
        return no_change();
    }
    let path = crate::agent_home_config::resolve_writable_config_path(&settings.session_data_mode)?;
    let Some(section) = selected_section(&read_text(&path), provider_id.as_deref()) else {
        return no_change();
    };
    let Some(parent) = parent_target(&section) else {
        return no_change();
    };
    let cached = CATALOGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&parent.cache_key)
        .cloned();
    let remote = if let Some(c) = cached.filter(|c| {
        c.fetched_at >= started
            || (!force
                && c.fetched_at.elapsed()
                    < if c.models.is_some() {
                        SUCCESS_TTL
                    } else {
                        FAILURE_TTL
                    })
    }) {
        c.models.unwrap_or_default()
    } else {
        let result = fetch_catalog(&parent).await;
        CATALOGS.lock().unwrap_or_else(|e| e.into_inner()).insert(
            parent.cache_key.clone(),
            CachedCatalog {
                fetched_at: Instant::now(),
                models: result.clone(),
            },
        );
        result.unwrap_or_default()
    };
    let candidates = candidate_models(&section, &remote);
    let preferred = section.fields.get("model").unwrap_or(&section.id);
    let native_proxy = normalize_provider_mode(
        section
            .fields
            .get(APP_PROVIDER_MODE_KEY)
            .map(String::as_str),
    ) == PROVIDER_MODE_GROK_BUILD_PROXY;
    let mut pending = {
        let cache = PROBES.lock().unwrap_or_else(|e| e.into_inner());
        let mut targets = candidates
            .iter()
            .filter(|m| is_chat_model(&m.id))
            .filter(|m| !native_proxy || native_model_supported(&remote, &m.id))
            .filter_map(|m| target_for(&section, m))
            .filter(|t| {
                cache
                    .get(&t.cache_key)
                    .is_none_or(|p| !p.fresh(Instant::now()))
            })
            .collect::<Vec<_>>();
        targets.sort_by_key(|t| (t.model != *preferred, cache.contains_key(&t.cache_key)));
        targets
    };
    pending.truncate(12);
    let mut probes = stream::iter(pending)
        .map(|target| async move {
            let ok = tokio::time::timeout(PROBE_TIMEOUT, probe_model(&target))
                .await
                .unwrap_or(false);
            (target.cache_key, ok)
        })
        .buffer_unordered(2);
    let mut failed = 0;
    let mut checked = 0;
    while let Ok(Some((key, ok))) = tokio::time::timeout_at(deadline, probes.next()).await {
        PROBES.lock().unwrap_or_else(|e| e.into_inner()).insert(
            key,
            CachedProbe {
                checked_at: Instant::now(),
                ok,
            },
        );
        checked += 1;
        if !ok {
            failed += 1;
        }
    }
    drop(probes);
    let updated = crate::agent_home_config::with_config_write_lock(|| {
        let current = read_text(&path);
        let Some(next) = apply_candidates(&current, &section, &candidates) else {
            return Ok::<_, String>(0);
        };
        let changed = next != current;
        if changed {
            write_text(&path, &next)?;
        }
        Ok(usize::from(changed || checked > 0))
    })?;
    Ok(ProviderModelsRefreshResult {
        providers: list_custom_providers()?,
        updated,
        failed,
    })
}

#[cfg(test)]
#[path = "provider_model_refresh_tests.rs"]
mod tests;
